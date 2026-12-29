//! 宣言された形式の完全入力で照合する、容量固定の raw policy/value キャッシュ。

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use rshogi_core::position::Position;

use crate::features::{FEATURES1_SIZE, FEATURES2_SIZE, MAX_MOVE_LABEL_NUM, make_input_features};
use crate::input::{BasicKey, KEY_WORDS, pack_basic, zeroed};
use crate::{
    EncodedBatch, EncodedInput, Evaluator, FirstInference, InputBatchBuffer, InputBuffer,
    InputFormat, LegalLabels, token_features, tokens,
};

mod legal;
mod parallel;
pub use parallel::ParallelCache;

type TokenKey = [u8; tokens::TOKEN_COUNT];
type TokenRowKey = [u8; token_features::KEY_LEN];

struct Entry<K> {
    key: K,
    logits: [f32; MAX_MOVE_LABEL_NUM],
    value: f32,
    occupied: bool,
}

impl<K: Eq> Entry<K> {
    fn lookup(&self, key: &K, labels: &[usize], logits: &mut [f32]) -> Result<Option<f32>> {
        if !self.occupied || self.key != *key {
            return Ok(None);
        }
        ensure!(labels.iter().all(|&label| label < MAX_MOVE_LABEL_NUM), "invalid legal label");
        for &label in labels {
            logits[label] = self.logits[label];
        }
        Ok(Some(self.value))
    }
}

struct Table<K> {
    entries: Vec<Entry<K>>,
    sets: Sets,
    first: Vec<f32>,
    second: Vec<f32>,
    bytes: usize,
}

/// 集合連想の枠の数と、枠ごとの使った順。
struct Sets {
    /// 1 つの key を置ける連続した枠の数。1 は直接写像。
    ways: usize,
    /// 集合連想のときだけ持つ。集合の中で大きいほど後に使った枠。
    used: Vec<u64>,
}

/// 予算から除く表の固定部分。直接写像の件数と計上 bytes は、枠数の欄の大きさに依存させない。
const SETS_FIXED_BYTES: usize = size_of::<Sets>();

enum Cache {
    Basic(Table<BasicKey>),
    Tokens(Table<TokenKey>),
    TokenRows(Table<TokenRowKey>, InputBuffer),
}

impl<K: Copy + Eq + Hash> Table<K> {
    fn with_ways(
        bytes: usize,
        empty_key: K,
        first_len: usize,
        second_len: usize,
        ways: usize,
    ) -> Result<Self> {
        ensure!((1..=MAX_CACHE_WAYS).contains(&ways), "invalid NN cache ways");
        let overhead =
            size_of::<Cache>() - SETS_FIXED_BYTES + (first_len + second_len) * size_of::<f32>();
        ensure!(bytes > overhead, "cache budget is too small");
        let per_entry = size_of::<Entry<K>>() + if ways > 1 { size_of::<u64>() } else { 0 };
        let count = (bytes - overhead) / per_entry / ways * ways;
        ensure!(count > 0, "cache has no entries");
        let mut entries = Vec::new();
        entries.try_reserve_exact(count)?;
        entries.resize_with(count, || Entry {
            key: empty_key,
            logits: [0.0; MAX_MOVE_LABEL_NUM],
            value: 0.0,
            occupied: false,
        });
        let mut first = Vec::new();
        first.try_reserve_exact(first_len)?;
        first.resize(first_len, 0.0);
        let mut second = Vec::new();
        second.try_reserve_exact(second_len)?;
        second.resize(second_len, 0.0);
        let used = if ways > 1 { zeroed(count)? } else { Vec::new() };
        let allocated = size_of::<Cache>() - SETS_FIXED_BYTES
            + entries.capacity() * size_of::<Entry<K>>()
            + used.capacity() * size_of::<u64>()
            + (first.capacity() + second.capacity()) * size_of::<f32>();
        ensure!(allocated <= bytes, "cache allocation exceeds budget");
        Ok(Self {
            entries,
            sets: Sets { ways, used },
            first,
            second,
            bytes: allocated,
        })
    }

    #[cfg(test)]
    fn index(&self, key: &K) -> usize {
        table_index(key, self.entries.len())
    }

    /// key を置ける枠の範囲。
    fn set(&self, key: &K) -> std::ops::Range<usize> {
        set_range(key, self.entries.len(), self.sets.ways)
    }

    fn find(&self, key: &K) -> Option<usize> {
        let entries = &self.entries;
        self.set(key).find(|&i| entries[i].occupied && entries[i].key == *key)
    }

    /// 登録先の枠。同じ key、空き、最も前に使った枠の順に選ぶ。
    fn victim(&self, key: &K) -> usize {
        let range = self.set(key);
        if self.sets.ways == 1 {
            return range.start;
        }
        choose_way(&self.entries[range.clone()], &self.sets.used[range.clone()], key) + range.start
    }

    fn touch(&mut self, index: usize) {
        touch_way(&mut self.sets.used, self.sets.ways, index);
    }

    fn clear(&mut self) {
        for entry in &mut self.entries {
            entry.occupied = false;
        }
        self.sets.used.fill(0);
    }
}

/// `len` 枠の表で key を置ける枠の範囲。1 枠なら hash で 1 か所に決まる。
fn set_range(key: &impl Hash, len: usize, ways: usize) -> std::ops::Range<usize> {
    let start = table_index(key, len / ways) * ways;
    start..start + ways
}

/// 集合の中で最も後に使った印を付ける。集合ごとの印なので、別の集合や shard と同期しない。
fn touch_way(used: &mut [u64], ways: usize, index: usize) {
    if ways > 1 {
        let start = index / ways * ways;
        let latest = used[start..start + ways].iter().max().copied().unwrap_or(0);
        used[index] = latest + 1;
    }
}

/// `NNCacheWays` の上限。
pub const MAX_CACHE_WAYS: usize = 16;

/// 1 つの集合の中で、同じ key、空き、最も前に使った枠の順に登録先を選ぶ。
fn choose_way<K: Eq>(entries: &[Entry<K>], used: &[u64], key: &K) -> usize {
    if let Some(i) = entries.iter().position(|entry| entry.occupied && entry.key == *key) {
        return i;
    }
    if let Some(i) = entries.iter().position(|entry| !entry.occupied) {
        return i;
    }
    (0..entries.len()).min_by_key(|&i| used[i]).unwrap_or(0)
}

fn table_index(key: &impl Hash, len: usize) -> usize {
    let mut hash = DefaultHasher::new();
    key.hash(&mut hash);
    (hash.finish() % len as u64) as usize
}

fn count_duplicate_rows(input: EncodedBatch<'_>) -> u64 {
    (0..input.len())
        .filter(|&row| {
            let current = input.row(row).expect("batch row");
            (0..row).any(|previous| {
                let previous = input.row(previous).expect("batch row");
                current.token_row() == previous.token_row()
                    && current.basic_key() == previous.basic_key()
            })
        })
        .count() as u64
}

impl<K: BatchKey> Table<K> {
    fn lookup(
        &mut self,
        input: EncodedInput<'_>,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        let key = K::from_input(input)?;
        let Some(index) = self.find(&key) else {
            return Ok(None);
        };
        let value = self.entries[index].lookup(&key, labels, logits)?;
        self.touch(index);
        Ok(value)
    }

    fn store(&mut self, input: EncodedInput<'_>, value: f32, logits: &[f32]) -> Result<()> {
        let key = K::from_input(input)?;
        let index = self.victim(&key);
        let entry = &mut self.entries[index];
        entry.key = *key;
        entry.value = value;
        entry.logits.copy_from_slice(logits);
        entry.occupied = true;
        self.touch(index);
        Ok(())
    }
}

fn evaluate_entry<K: Copy + Eq, E: Evaluator>(
    entry: &mut Entry<K>,
    key: K,
    inner: &mut E,
    pos: &Position,
    input: EncodedInput<'_>,
    logits: &mut [f32],
    stats: &mut CacheStats,
) -> Result<f32> {
    if entry.occupied && entry.key == key {
        logits.copy_from_slice(&entry.logits);
        stats.hits += 1;
        return Ok(entry.value);
    }
    stats.nn_calls += 1;
    let value = match inner.evaluate_encoded(input, logits)? {
        Some(value) => value,
        None => inner.evaluate(pos, logits)?,
    };
    ensure!(value.is_finite() && (0.0..=1.0).contains(&value), "invalid value probability");
    ensure!(logits.iter().all(|x| x.is_finite()), "non-finite policy logit");
    entry.key = key;
    entry.logits.copy_from_slice(logits);
    entry.value = value;
    entry.occupied = true;
    Ok(value)
}

impl Table<BasicKey> {
    fn key(&mut self, pos: &Position) -> BasicKey {
        self.first.fill(0.0);
        self.second.fill(0.0);
        make_input_features(pos, &mut self.first, &mut self.second);
        pack_basic(&self.first, &self.second)
    }
}

impl<K: Copy + Eq + Hash> Table<K> {
    /// 登録済みならその枠、無ければ登録先の枠。
    fn slot(&self, key: &K) -> usize {
        self.find(key).unwrap_or_else(|| self.victim(key))
    }
}

impl Cache {
    #[cfg(test)]
    fn new(bytes: usize, format: InputFormat) -> Result<Self> {
        Self::with_ways(bytes, format, 1)
    }

    fn with_ways(bytes: usize, format: InputFormat, ways: usize) -> Result<Self> {
        match format {
            InputFormat::Basic => Ok(Self::Basic(Table::with_ways(
                bytes,
                [0; KEY_WORDS],
                FEATURES1_SIZE,
                FEATURES2_SIZE,
                ways,
            )?)),
            InputFormat::StmTokensV1 => {
                Ok(Self::Tokens(Table::with_ways(bytes, [0; tokens::TOKEN_COUNT], 0, 0, ways)?))
            }
            InputFormat::StmTokensV2(_) => {
                let input = InputBuffer::new(format)?;
                let row = input.allocated_bytes() - size_of::<InputBuffer>();
                ensure!(bytes > row, "cache budget is too small");
                let mut table =
                    Table::with_ways(bytes - row, [0; token_features::KEY_LEN], 0, 0, ways)?;
                table.bytes += row;
                Ok(Self::TokenRows(table, input))
            }
        }
    }

    fn clear(&mut self) {
        match self {
            Self::Basic(table) => table.clear(),
            Self::Tokens(table) => table.clear(),
            Self::TokenRows(table, _) => table.clear(),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Basic(table) => table.bytes,
            Self::Tokens(table) => table.bytes,
            Self::TokenRows(table, _) => table.bytes,
        }
    }

    fn evaluate<E: Evaluator>(
        &mut self,
        inner: &mut E,
        pos: &Position,
        logits: &mut [f32],
        stats: &mut CacheStats,
    ) -> Result<f32> {
        match self {
            Self::Basic(table) => {
                let key = table.key(pos);
                let index = table.slot(&key);
                let input = EncodedInput::basic_encoded(&table.first, &table.second);
                let value = evaluate_entry(
                    &mut table.entries[index],
                    key,
                    inner,
                    pos,
                    input,
                    logits,
                    stats,
                )?;
                table.touch(index);
                Ok(value)
            }
            Self::Tokens(table) => {
                let key = tokens::encode(pos)?;
                let index = table.slot(&key);
                let input = EncodedInput::tokens_encoded(&key);
                let value = evaluate_entry(
                    &mut table.entries[index],
                    key,
                    inner,
                    pos,
                    input,
                    logits,
                    stats,
                )?;
                table.touch(index);
                Ok(value)
            }
            Self::TokenRows(table, buffer) => {
                let key = TokenRowKey::from_input(buffer.encode_key(pos)?)?.into_owned();
                let index = table.slot(&key);
                let entry = &mut table.entries[index];
                // マスの特徴は照合に使わないので、外れたときだけ作る。
                let input = if entry.occupied && entry.key == key {
                    buffer.view()
                } else {
                    buffer.complete(pos)
                };
                let value = evaluate_entry(entry, key, inner, pos, input, logits, stats)?;
                table.touch(index);
                Ok(value)
            }
        }
    }
}

trait BatchKey: Copy + Eq + Hash {
    fn empty() -> Self;
    fn from_input(input: EncodedInput<'_>) -> Result<Cow<'_, Self>>;
}

impl BatchKey for BasicKey {
    fn empty() -> Self {
        [0; KEY_WORDS]
    }
    fn from_input(input: EncodedInput<'_>) -> Result<Cow<'_, Self>> {
        if let Some(key) = input.basic_key() {
            return Ok(Cow::Borrowed(key));
        }
        let (first, second) = input.basic().context("basic input required")?;
        Ok(Cow::Owned(pack_basic(first, second)))
    }
}
impl BatchKey for TokenKey {
    fn empty() -> Self {
        [0; tokens::TOKEN_COUNT]
    }
    fn from_input(input: EncodedInput<'_>) -> Result<Cow<'_, Self>> {
        input
            .tokens()
            .map(Cow::Borrowed)
            .ok_or_else(|| anyhow::anyhow!("token input required"))
    }
}
impl BatchKey for TokenRowKey {
    fn empty() -> Self {
        [0; token_features::KEY_LEN]
    }
    fn from_input(input: EncodedInput<'_>) -> Result<Cow<'_, Self>> {
        let (InputFormat::StmTokensV2(features), Some(row)) = (input.format(), input.token_row())
        else {
            anyhow::bail!("stm-tokens-v2 input required");
        };
        Ok(Cow::Owned(token_features::row_key(row, features)))
    }
}

struct BatchOutput {
    format: InputFormat,
    capacity: usize,
    values: Vec<f32>,
    policies: Vec<f32>,
}
impl BatchOutput {
    fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        Ok(Self {
            format,
            capacity,
            values: zeroed(capacity)?,
            policies: zeroed(capacity * MAX_MOVE_LABEL_NUM)?,
        })
    }
    fn validate(&self, input: EncodedBatch<'_>, values: &[f32], policies: &[f32]) -> Result<()> {
        ensure!(input.format() == self.format, "encoded batch format mismatch");
        ensure!(input.len() <= self.capacity, "batch capacity exceeded");
        ensure!(
            values.len() == input.len() && policies.len() == input.len() * MAX_MOVE_LABEL_NUM,
            "incorrect output buffers"
        );
        Ok(())
    }
    fn validate_outputs(&self, n: usize) -> Result<()> {
        ensure!(
            self.values[..n].iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
            "invalid value probability"
        );
        ensure!(
            self.policies[..n * MAX_MOVE_LABEL_NUM].iter().all(|v| v.is_finite()),
            "non-finite policy logit"
        );
        Ok(())
    }
    fn heap_bytes(&self) -> usize {
        (self.values.capacity() + self.policies.capacity()) * size_of::<f32>()
    }
}
struct BatchState<K> {
    output: BatchOutput,
    misses: InputBatchBuffer,
    keys: Vec<K>,
    slots: Vec<usize>,
    miss_rows: Vec<usize>,
}
impl<K: BatchKey> BatchState<K> {
    fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        Ok(Self {
            output: BatchOutput::new(format, capacity)?,
            misses: InputBatchBuffer::new(format, capacity)?,
            keys: {
                let mut keys = Vec::new();
                keys.try_reserve_exact(capacity)?;
                keys.resize(capacity, K::empty());
                keys
            },
            slots: zeroed(capacity)?,
            miss_rows: zeroed(capacity)?,
        })
    }
    fn heap_bytes(&self) -> usize {
        self.output.heap_bytes() + self.misses.allocated_bytes() - size_of::<InputBatchBuffer>()
            + self.keys.capacity() * size_of::<K>()
            + (self.slots.capacity() + self.miss_rows.capacity()) * size_of::<usize>()
    }
    fn count_duplicate_misses(&self, count: usize) -> u64 {
        let rows = &self.miss_rows[..count];
        rows.iter()
            .enumerate()
            .filter(|&(i, &row)| {
                rows[..i].iter().any(|&previous| self.keys[previous] == self.keys[row])
            })
            .count() as u64
    }
    fn evaluate<E: Evaluator>(
        &mut self,
        table: &mut Table<K>,
        inner: &mut E,
        input: EncodedBatch<'_>,
        outputs: (&mut [f32], &mut [f32]),
        counters: (&mut CacheStats, &mut BatchRows, Option<&mut u64>),
    ) -> Result<()> {
        let (values, policies) = outputs;
        let (stats, rows, duplicates) = counters;
        let n = input.len();
        let mut count = 0;
        for row in 0..n {
            let key = K::from_input(input.row(row).expect("validated batch row"))?;
            self.keys[row] = *key;
            match table.find(&key) {
                Some(slot) => {
                    self.slots[row] = slot;
                    table.touch(slot);
                }
                None => {
                    self.miss_rows[count] = row;
                    count += 1;
                }
            }
        }
        if count != 0 {
            if let Some(total) = duplicates {
                *total += self.count_duplicate_misses(count);
            }
            self.misses.clear();
            let backend_input = if count == n {
                input
            } else {
                for &row in &self.miss_rows[..count] {
                    self.misses.push_encoded(input.row(row).expect("validated miss row"))?;
                }
                self.misses.view()
            };
            stats.nn_calls += 1;
            rows.record(count);
            inner.evaluate_encoded_batch(
                backend_input,
                &mut self.output.values[..count],
                &mut self.output.policies[..count * MAX_MOVE_LABEL_NUM],
            )?;
            self.output.validate_outputs(count)?;
            // miss 行は昇順かつ row >= compact index。逆順コピーなら未読の結果を壊さない。
            for compact in (0..count).rev() {
                let row = self.miss_rows[compact];
                if row != compact {
                    self.output.values[row] = self.output.values[compact];
                    self.output.policies.copy_within(
                        compact * MAX_MOVE_LABEL_NUM..(compact + 1) * MAX_MOVE_LABEL_NUM,
                        row * MAX_MOVE_LABEL_NUM,
                    );
                }
            }
        }
        let mut miss = 0;
        for row in 0..n {
            if miss < count && self.miss_rows[miss] == row {
                miss += 1;
                continue;
            }
            let entry = &table.entries[self.slots[row]];
            self.output.values[row] = entry.value;
            self.output.policies[row * MAX_MOVE_LABEL_NUM..(row + 1) * MAX_MOVE_LABEL_NUM]
                .copy_from_slice(&entry.logits);
        }
        // 全 hit を読み終えてから登録する。同一 batch 内の衝突で hit が失われるのを防ぐ。
        for &row in &self.miss_rows[..count] {
            let slot = table.victim(&self.keys[row]);
            table.touch(slot);
            let entry = &mut table.entries[slot];
            entry.key = self.keys[row];
            entry.value = self.output.values[row];
            entry.logits.copy_from_slice(
                &self.output.policies[row * MAX_MOVE_LABEL_NUM..(row + 1) * MAX_MOVE_LABEL_NUM],
            );
            entry.occupied = true;
        }
        stats.hits += (n - count) as u64;
        values.copy_from_slice(&self.output.values[..n]);
        policies.copy_from_slice(&self.output.policies[..n * MAX_MOVE_LABEL_NUM]);
        Ok(())
    }
}
enum BatchWorkspace {
    Direct(BatchOutput),
    Basic(BatchState<BasicKey>),
    Tokens(BatchState<TokenKey>),
    TokenRows(BatchState<TokenRowKey>),
}
impl BatchWorkspace {
    fn new(format: InputFormat, capacity: usize, cached: bool) -> Result<Self> {
        let input_bytes = InputBatchBuffer::required_heap_bytes(format, capacity)?;
        let key_bytes = match format {
            InputFormat::Basic => size_of::<BasicKey>(),
            InputFormat::StmTokensV1 => size_of::<TokenKey>(),
            InputFormat::StmTokensV2(_) => size_of::<TokenRowKey>(),
        };
        let row_bytes = (MAX_MOVE_LABEL_NUM + 1) * size_of::<f32>()
            + if cached {
                key_bytes + 2 * size_of::<usize>()
            } else {
                0
            };
        let heap = capacity
            .checked_mul(row_bytes)
            .and_then(|bytes| bytes.checked_add(if cached { input_bytes } else { 0 }))
            .ok_or_else(|| anyhow::anyhow!("batch workspace size overflow"))?;
        ensure!(
            heap.checked_add(size_of::<Self>())
                .is_some_and(|bytes| bytes <= isize::MAX as usize),
            "batch workspace size overflow"
        );
        if !cached {
            return Ok(Self::Direct(BatchOutput::new(format, capacity)?));
        }
        match format {
            InputFormat::Basic => Ok(Self::Basic(BatchState::new(format, capacity)?)),
            InputFormat::StmTokensV1 => Ok(Self::Tokens(BatchState::new(format, capacity)?)),
            InputFormat::StmTokensV2(_) => Ok(Self::TokenRows(BatchState::new(format, capacity)?)),
        }
    }
    fn output(&self) -> &BatchOutput {
        match self {
            Self::Direct(out) => out,
            Self::Basic(state) => &state.output,
            Self::Tokens(state) => &state.output,
            Self::TokenRows(state) => &state.output,
        }
    }
    fn output_mut(&mut self) -> &mut BatchOutput {
        match self {
            Self::Direct(out) => out,
            Self::Basic(state) => &mut state.output,
            Self::Tokens(state) => &mut state.output,
            Self::TokenRows(state) => &mut state.output,
        }
    }
    fn bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::Direct(out) => out.heap_bytes(),
                Self::Basic(state) => state.heap_bytes(),
                Self::Tokens(state) => state.heap_bytes(),
                Self::TokenRows(state) => state.heap_bytes(),
            }
    }
}

/// 最後の reset 以降の評価要求と、実際の backend 呼び出し。
/// batch は複数局面を一度に推論するため、requests は hits + nn_calls と一致しない。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// キャッシュを含む評価要求数。
    pub requests: u64,
    /// backend を呼んだ数。batch は局面数にかかわらず 1。失敗した呼び出しも含む。
    pub nn_calls: u64,
    /// キャッシュから返した数。
    pub hits: u64,
}

/// 1 件に保存する policy の範囲。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PolicyStorage {
    /// 2187 個すべての logit。全出力を返す API と合法手だけを読む API の両方で再利用する。
    #[default]
    FullPolicy,
    /// 合法手の label と logit だけ。合法手だけを読む API でのみ再利用し、全出力の API は backend へ委譲する。
    LegalMoves,
}

struct BatchRows {
    positions: u64,
    histogram: Vec<AtomicU64>,
}

impl BatchRows {
    fn new(capacity: usize) -> Result<Self> {
        let mut rows = Self {
            positions: 0,
            histogram: Vec::new(),
        };
        rows.ensure_capacity(capacity)?;
        Ok(rows)
    }

    fn ensure_capacity(&mut self, rows: usize) -> Result<()> {
        if rows >= self.histogram.len() {
            let bins = rows.checked_add(1).context("batch histogram size overflow")?;
            self.histogram.try_reserve_exact(bins - self.histogram.len())?;
            self.histogram.resize_with(bins, AtomicU64::default);
        }
        Ok(())
    }

    fn add_calls(&mut self, rows: usize, calls: u64) {
        if let Some(count) = self.histogram.get_mut(rows) {
            *count.get_mut() += calls;
        } else {
            self.ensure_capacity(rows).expect("batch histogram allocation");
            *self.histogram[rows].get_mut() = calls;
        }
    }

    fn record(&mut self, rows: usize) {
        self.add_calls(rows, 1);
        self.positions += rows as u64;
    }
}

/// 宣言した入力だけに依存する決定的な evaluator を所有し、生の出力を再利用する。
/// モデル・provider を変えるときは新しく構築し、対局境界では clear を呼ぶ。
pub struct CachedEvaluator<E> {
    inner: E,
    cache: Option<Box<Cache>>,
    legal: Option<Box<legal::LegalCache>>,
    stats: CacheStats,
    rows: BatchRows,
    duplicate_misses: Option<u64>,
    batch: Option<Box<BatchWorkspace>>,
}

/// キャッシュミスを処理する backend の診断用ラッパー。
pub struct TracedEvaluator<'a, E>(E, &'a FirstInference);

impl<E: Evaluator> TracedEvaluator<'_, E> {
    fn measure<T>(
        &mut self,
        evaluate: impl FnOnce(&mut E) -> Result<T>,
        dispatched: impl FnOnce(&T) -> bool,
    ) -> Result<T> {
        let submitted = Instant::now();
        let result = evaluate(&mut self.0);
        match &result {
            Ok(value) if dispatched(value) => self.1.record(submitted, Some(Instant::now())),
            Err(_) => self.1.record(submitted, None),
            Ok(_) => (),
        }
        result
    }
}

impl<E: Evaluator> Evaluator for TracedEvaluator<'_, E> {
    fn input_format(&self) -> Option<InputFormat> {
        self.0.input_format()
    }

    #[cfg(feature = "inference-diagnostics")]
    fn inference_timings(&self) -> Option<crate::InferenceTimings> {
        self.0.inference_timings()
    }

    fn inference_slots(&mut self) -> Option<&mut crate::inference::InferenceSlots> {
        self.0.inference_slots()
    }

    fn evaluate_encoded(
        &mut self,
        input: EncodedInput<'_>,
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        self.measure(|inner| inner.evaluate_encoded(input, logits), Option::is_some)
    }

    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        logits: &mut [f32],
    ) -> Result<()> {
        self.measure(|inner| inner.evaluate_encoded_batch(input, values, logits), |_| true)
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        self.0.evaluate_traced(position, logits, self.1)
    }
}

impl<E: Evaluator> CachedEvaluator<E> {
    /// 上限 MiB を指定する。0 は特徴量作成もせず backend へ委譲する。
    /// 0 以外では、backend が対応する入力形式を宣言している必要がある。
    pub fn new(inner: E, mib: usize) -> Result<Self> {
        Self::with_storage(inner, mib, PolicyStorage::FullPolicy)
    }

    /// `new` と同じ予算で、1 件に保存する policy の範囲を選ぶ。
    pub fn with_storage(inner: E, mib: usize, storage: PolicyStorage) -> Result<Self> {
        Self::with_storage_and_ways(inner, mib, storage, 1)
    }

    /// `with_storage` に加え、1 つの局面を置ける枠の数 (1〜[`MAX_CACHE_WAYS`]) を選ぶ。
    /// 1 は 1 か所に決まる直接写像。
    pub fn with_storage_and_ways(
        inner: E,
        mib: usize,
        storage: PolicyStorage,
        ways: usize,
    ) -> Result<Self> {
        Self::build(inner, mib, storage, ways, 1)
    }

    fn build(
        mut inner: E,
        mib: usize,
        storage: PolicyStorage,
        ways: usize,
        sync_capacity: usize,
    ) -> Result<Self> {
        ensure!(mib <= 1024, "NN cache must be 0..=1024 MiB");
        ensure!((1..=MAX_CACHE_WAYS).contains(&ways), "invalid NN cache ways");
        let (mut cache, mut legal) = (None, None);
        if mib != 0 {
            let format = inner
                .input_format()
                .ok_or_else(|| anyhow::anyhow!("NN cache requires a supported input format"))?;
            let bytes = mib * 1024 * 1024;
            match storage {
                PolicyStorage::FullPolicy => {
                    cache = Some(Box::new(Cache::with_ways(bytes, format, ways)?))
                }
                PolicyStorage::LegalMoves => {
                    legal = Some(Box::new(legal::LegalCache::with_ways(bytes, format, ways)?))
                }
            }
        }
        let slot_capacity = inner.inference_slots().map_or(0, |slots| slots.layout().2);
        let rows = BatchRows::new(sync_capacity.max(slot_capacity))?;
        Ok(Self {
            inner,
            cache,
            legal,
            stats: CacheStats::default(),
            rows,
            duplicate_misses: None,
            batch: None,
        })
    }

    /// 明示的 batch 用 workspace を追加確保する。cache の MiB 上限とは別に管理する。
    /// 0 MiB でも backend の入力形式と batch 対応の宣言を必要とする。
    pub fn with_batch_capacity(inner: E, mib: usize, capacity: usize) -> Result<Self> {
        Self::with_batch_capacity_and_storage(inner, mib, capacity, PolicyStorage::FullPolicy)
    }

    /// `with_batch_capacity` と同じ予算と workspace で、1 件に保存する policy の範囲を選ぶ。
    pub fn with_batch_capacity_and_storage(
        inner: E,
        mib: usize,
        capacity: usize,
        storage: PolicyStorage,
    ) -> Result<Self> {
        Self::with_batch_capacity_storage_and_ways(inner, mib, capacity, storage, 1)
    }

    /// `with_batch_capacity_and_storage` に加え、1 つの局面を置ける枠の数を選ぶ。
    pub fn with_batch_capacity_storage_and_ways(
        inner: E,
        mib: usize,
        capacity: usize,
        storage: PolicyStorage,
        ways: usize,
    ) -> Result<Self> {
        ensure!(
            capacity > 0 && inner.encoded_batch_capacity().is_some_and(|max| capacity <= max),
            "unsupported batch capacity"
        );
        let format = inner
            .input_format()
            .ok_or_else(|| anyhow::anyhow!("batch requires an input format"))?;
        let mut evaluator = Self::build(inner, mib, storage, ways, capacity)?;
        let batch = BatchWorkspace::new(format, capacity, mib != 0)?;
        evaluator.batch = Some(Box::new(batch));
        Ok(evaluator)
    }

    /// backend に渡した局面数。失敗した試行も含み、reset_stats と clear でゼロになる。
    pub fn nn_positions(&self) -> u64 {
        self.rows.positions
    }

    /// 単独の評価を 1 行として、穴埋め前の行数と呼び出し回数を行数順に返す。
    pub fn batch_row_histogram(&self) -> impl Iterator<Item = (usize, u64)> {
        self.rows.histogram.iter().enumerate().filter_map(|(rows, count)| {
            let count = count.load(Relaxed);
            (count != 0).then_some((rows, count))
        })
    }

    /// キャッシュを使う batch の重複 miss の計数を切り替え、件数をリセットする。
    pub fn set_count_duplicate_misses(&mut self, enabled: bool) {
        self.duplicate_misses = enabled.then_some(0);
    }

    /// 同一 batch で同じ入力の先行 miss がある行数。計測無効時は None。
    pub fn duplicate_misses(&self) -> Option<u64> {
        self.duplicate_misses
    }

    /// 明示的 batch の出力 staging・miss 入力・key・索引を含む別枠の bytes。
    pub fn batch_allocated_bytes(&self) -> usize {
        self.batch.as_ref().map_or(0, |batch| batch.bytes())
    }

    /// 保存済みの出力と統計を破棄する。モデル自体は保持する。
    pub fn clear(&mut self) {
        if let Some(cache) = &mut self.cache {
            cache.clear();
        }
        if let Some(legal) = &mut self.legal {
            legal.clear();
        }
        self.reset_stats();
    }

    /// 保存済みの出力を保ち、計数だけをリセットする。
    pub fn reset_stats(&mut self) {
        self.stats = CacheStats::default();
        self.rows.positions = 0;
        for count in &mut self.rows.histogram {
            *count.get_mut() = 0;
        }
        self.duplicate_misses = self.duplicate_misses.map(|_| 0);
    }

    /// 同じキャッシュを使い、同期推論の時刻を記録してから通常の評価器へ戻す。
    pub fn with_inference_trace<R>(
        self,
        trace: &FirstInference,
        run: impl FnOnce(&mut CachedEvaluator<TracedEvaluator<'_, E>>) -> R,
    ) -> (Self, R) {
        let mut traced = self.map_inner(|inner| TracedEvaluator(inner, trace));
        let result = run(&mut traced);
        (traced.map_inner(|inner| inner.0), result)
    }

    fn map_inner<T>(self, map: impl FnOnce(E) -> T) -> CachedEvaluator<T> {
        let Self {
            inner,
            cache,
            legal,
            stats,
            rows,
            duplicate_misses,
            batch,
        } = self;
        CachedEvaluator {
            inner: map(inner),
            cache,
            legal,
            stats,
            rows,
            duplicate_misses,
            batch,
        }
    }

    /// 最後の reset 以降の統計。
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// scalar cache の key・出力・metadata・特徴量 buffer の bytes。batch workspace は含まない。
    pub fn allocated_bytes(&self) -> usize {
        self.cache.as_ref().map_or(0, |cache| cache.bytes())
            + self.legal.as_ref().map_or(0, |legal| legal.bytes())
    }
}

impl<E: Evaluator> Evaluator for CachedEvaluator<E> {
    #[cfg(feature = "inference-diagnostics")]
    fn inference_timings(&self) -> Option<crate::InferenceTimings> {
        self.inner.inference_timings()
    }

    fn input_format(&self) -> Option<InputFormat> {
        self.inner.input_format()
    }

    fn encoded_batch_capacity(&self) -> Option<usize> {
        self.batch.as_ref().map(|batch| batch.output().capacity)
    }

    fn inference_slots(&mut self) -> Option<&mut crate::inference::InferenceSlots> {
        self.inner.inference_slots()
    }

    fn parallel_inference(&mut self) -> Option<crate::inference::ParallelInference<'_>> {
        ParallelCache::borrow(self)
    }

    fn record_inference_batch(&mut self, input: EncodedBatch<'_>) {
        self.stats.requests += input.len() as u64;
        self.stats.nn_calls += 1;
        self.rows.record(input.len());
        if let Some(duplicates) = &mut self.duplicate_misses
            && (self.cache.is_some() || self.legal.is_some())
        {
            *duplicates += count_duplicate_rows(input);
        }
    }

    fn store_inferred_batch(
        &mut self,
        input: EncodedBatch<'_>,
        labels: LegalLabels<'_>,
        values: &[f32],
        policies: &[f32],
    ) -> Result<()> {
        for (row, (&value, logits)) in
            values.iter().zip(policies.as_chunks::<MAX_MOVE_LABEL_NUM>().0).enumerate()
        {
            let encoded = input.row(row).context("missing input for batch row")?;
            match (self.legal.as_deref_mut(), self.cache.as_deref_mut()) {
                (Some(table), _) => table.store(
                    encoded,
                    labels.row(row).context("missing legal labels for batch row")?,
                    value,
                    logits,
                )?,
                (_, Some(Cache::Basic(table))) => table.store(encoded, value, logits)?,
                (_, Some(Cache::Tokens(table))) => table.store(encoded, value, logits)?,
                (_, Some(Cache::TokenRows(table, _))) => table.store(encoded, value, logits)?,
                _ => break,
            }
        }
        Ok(())
    }

    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        let batch = self
            .batch
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("batch workspace is not prepared"))?;
        batch.output().validate(input, values, policies)?;
        self.stats.requests += input.len() as u64;
        if input.is_empty() {
            return Ok(());
        }
        match (self.cache.as_deref_mut(), batch.as_mut()) {
            (None, workspace) => {
                let out = workspace.output_mut();
                self.stats.nn_calls += 1;
                self.rows.record(input.len());
                self.inner.evaluate_encoded_batch(
                    input,
                    &mut out.values[..input.len()],
                    &mut out.policies[..policies.len()],
                )?;
                out.validate_outputs(input.len())?;
                values.copy_from_slice(&out.values[..values.len()]);
                policies.copy_from_slice(&out.policies[..policies.len()]);
            }
            (Some(Cache::Basic(table)), BatchWorkspace::Basic(state)) => state.evaluate(
                table,
                &mut self.inner,
                input,
                (values, policies),
                (&mut self.stats, &mut self.rows, self.duplicate_misses.as_mut()),
            )?,
            (Some(Cache::Tokens(table)), BatchWorkspace::Tokens(state)) => state.evaluate(
                table,
                &mut self.inner,
                input,
                (values, policies),
                (&mut self.stats, &mut self.rows, self.duplicate_misses.as_mut()),
            )?,
            (Some(Cache::TokenRows(table, _)), BatchWorkspace::TokenRows(state)) => state
                .evaluate(
                    table,
                    &mut self.inner,
                    input,
                    (values, policies),
                    (&mut self.stats, &mut self.rows, self.duplicate_misses.as_mut()),
                )?,
            _ => anyhow::bail!("batch workspace format mismatch"),
        }
        Ok(())
    }

    fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
        self.stats.requests += 1;
        let Some(cache) = &mut self.cache else {
            self.stats.nn_calls += 1;
            self.rows.record(1);
            return self.inner.evaluate(pos, logits);
        };
        ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        let previous = self.stats.nn_calls;
        let result = cache.evaluate(&mut self.inner, pos, logits, &mut self.stats);
        if self.stats.nn_calls != previous {
            self.rows.record(1);
        }
        result
    }

    fn lookup_cached_legal(
        &mut self,
        input: EncodedInput<'_>,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<Option<f32>> {
        ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        let value = match (self.legal.as_deref(), self.cache.as_deref_mut()) {
            (Some(legal::LegalCache::Basic(table)), _) => table.lookup(input, labels, logits)?,
            (Some(legal::LegalCache::Tokens(table)), _) => table.lookup(input, labels, logits)?,
            (Some(legal::LegalCache::TokenRows(table)), _) => {
                table.lookup(input, labels, logits)?
            }
            (_, Some(Cache::Basic(table))) => table.lookup(input, labels, logits)?,
            (_, Some(Cache::Tokens(table))) => table.lookup(input, labels, logits)?,
            (_, Some(Cache::TokenRows(table, _))) => table.lookup(input, labels, logits)?,
            _ => None,
        };
        if value.is_some() {
            self.stats.requests += 1;
            self.stats.hits += 1;
        }
        Ok(value)
    }

    fn evaluate_legal(
        &mut self,
        pos: &Position,
        labels: &[usize],
        logits: &mut [f32],
    ) -> Result<f32> {
        let Some(legal) = &mut self.legal else {
            return self.evaluate(pos, logits);
        };
        self.stats.requests += 1;
        ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        let previous = self.stats.nn_calls;
        let result = legal.evaluate(&mut self.inner, pos, labels, logits, &mut self.stats);
        if self.stats.nn_calls != previous {
            self.rows.record(1);
        }
        result
    }

    fn evaluate_encoded_batch_legal(
        &mut self,
        input: EncodedBatch<'_>,
        labels: LegalLabels<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        let (Some(legal), Some(batch)) = (self.legal.as_deref_mut(), self.batch.as_deref_mut())
        else {
            return self.evaluate_encoded_batch(input, values, policies);
        };
        batch.output().validate(input, values, policies)?;
        self.stats.requests += input.len() as u64;
        if input.is_empty() {
            return Ok(());
        }
        let outputs = (values, policies);
        let counters = (&mut self.stats, &mut self.rows, self.duplicate_misses.as_mut());
        match (legal, batch) {
            (legal::LegalCache::Basic(table), BatchWorkspace::Basic(state)) => {
                table.evaluate_batch(state, &mut self.inner, input, labels, outputs, counters)
            }
            (legal::LegalCache::Tokens(table), BatchWorkspace::Tokens(state)) => {
                table.evaluate_batch(state, &mut self.inner, input, labels, outputs, counters)
            }
            (legal::LegalCache::TokenRows(table), BatchWorkspace::TokenRows(state)) => {
                table.evaluate_batch(state, &mut self.inner, input, labels, outputs, counters)
            }
            _ => anyhow::bail!("batch workspace format mismatch"),
        }
    }
}

#[cfg(test)]
mod tests {
    pub(crate) fn v2_format() -> InputFormat {
        InputFormat::StmTokensV2(crate::TokenFeatures {
            attacks: true,
            position: Some(crate::PositionRules::default()),
        })
    }

    use super::*;

    /// 予算に数える表の固定部分。
    fn cache_struct_bytes() -> usize {
        size_of::<Cache>() - SETS_FIXED_BYTES
    }

    struct BatchFake {
        slots: Option<crate::inference::InferenceSlots>,
        format: InputFormat,
        calls: usize,
        rows: Vec<usize>,
        fail: bool,
        invalid: bool,
        invalid_policy: bool,
    }
    impl Evaluator for BatchFake {
        fn inference_slots(&mut self) -> Option<&mut crate::inference::InferenceSlots> {
            self.slots.as_mut()
        }
        fn input_format(&self) -> Option<InputFormat> {
            Some(self.format)
        }
        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(8)
        }
        fn evaluate(&mut self, _: &Position, _: &mut [f32]) -> Result<f32> {
            anyhow::bail!("unexpected scalar fallback")
        }
        fn evaluate_encoded_batch(
            &mut self,
            input: EncodedBatch<'_>,
            values: &mut [f32],
            policies: &mut [f32],
        ) -> Result<()> {
            self.calls += 1;
            self.rows.push(input.len());
            for (row, value) in values.iter_mut().enumerate() {
                *value = 0.25;
                policies[row * MAX_MOVE_LABEL_NUM..(row + 1) * MAX_MOVE_LABEL_NUM]
                    .fill(input_marker(input.row(row).unwrap()));
            }
            ensure!(!self.fail, "backend failed");
            if self.invalid {
                values[0] = f32::NAN;
            }
            if self.invalid_policy {
                policies[0] = f32::NAN;
            }
            Ok(())
        }
    }
    fn batch_fake(format: InputFormat) -> BatchFake {
        BatchFake {
            slots: None,
            format,
            calls: 0,
            rows: Vec::new(),
            fail: false,
            invalid: false,
            invalid_policy: false,
        }
    }
    fn batch_positions() -> Result<Vec<Position>> {
        [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
            "4k4/9/9/9/9/9/9/9/4K4 b R 1",
        ]
        .iter()
        .map(|sfen| {
            let mut pos = Position::new();
            pos.set_sfen(sfen)?;
            Ok(pos)
        })
        .collect()
    }
    fn noncolliding_batch_positions(cache: &Cache) -> Result<Vec<Position>> {
        let format = match cache {
            Cache::Basic(_) => InputFormat::Basic,
            Cache::Tokens(_) => InputFormat::StmTokensV1,
            Cache::TokenRows(..) => v2_format(),
        };
        let mut buffer = crate::InputBuffer::new(format)?;
        let mut positions = Vec::new();
        let mut slots = Vec::new();
        for rooks in 0..=2 {
            for pawns in 0..=18 {
                let mut hand = String::new();
                if rooks > 0 {
                    hand.push_str(&format!("{rooks}R"));
                }
                if pawns > 0 {
                    hand.push_str(&format!("{pawns}P"));
                }
                if hand.is_empty() {
                    hand.push('-');
                }
                let mut position = Position::new();
                position.set_sfen(&format!("4k4/9/9/9/9/9/9/9/4K4 b {hand} 1"))?;
                let input = buffer.encode(&position)?;
                let slot = match cache {
                    Cache::Basic(table) => table.index(BasicKey::from_input(input)?.as_ref()),
                    Cache::Tokens(table) => table.index(TokenKey::from_input(input)?.as_ref()),
                    Cache::TokenRows(table, _) => {
                        table.index(TokenRowKey::from_input(input)?.as_ref())
                    }
                };
                if slots.contains(&slot) {
                    continue;
                }
                slots.push(slot);
                positions.push(position);
                if positions.len() == 3 {
                    return Ok(positions);
                }
            }
        }
        anyhow::bail!("not enough distinct cache slots for batch fixture")
    }

    fn batch_buffer(
        format: InputFormat,
        positions: &[Position],
        rows: &[usize],
    ) -> Result<InputBatchBuffer> {
        let mut input = InputBatchBuffer::new(format, rows.len().max(1))?;
        for &row in rows {
            input.push(&positions[row])?;
        }
        Ok(input)
    }

    #[test]
    fn histogram_keeps_oversized_direct_calls_across_slot_borrows() -> Result<()> {
        use crate::inference::InferenceSlots;
        let format = InputFormat::StmTokensV1;
        let slots = InferenceSlots::new(2, move || Ok(batch_fake(format)))?;
        let mut evaluator = CachedEvaluator::new(slots, 0)?;
        let positions = batch_positions()?;
        let nine = batch_buffer(format, &positions, &[0; 9])?;
        let eleven = batch_buffer(format, &positions, &[1; 11])?;
        {
            let inference = evaluator.parallel_inference().unwrap();
            inference.cache.record(eleven.view());
            inference.cache.record(nine.view());
            inference.cache.record(eleven.view());
        }
        assert_eq!(evaluator.batch_row_histogram().collect::<Vec<_>>(), [(9, 1), (11, 2)]);
        assert_eq!(evaluator.nn_positions(), 31);
        let twelve = batch_buffer(format, &positions, &[0; 12])?;
        evaluator.record_inference_batch(twelve.view());
        evaluator.parallel_inference().unwrap().cache.record(nine.view());
        assert_eq!(evaluator.batch_row_histogram().collect::<Vec<_>>(), [(9, 2), (11, 2), (12, 1)]);
        assert_eq!(evaluator.nn_positions(), 52);
        assert_eq!(evaluator.stats().nn_calls, 5);
        evaluator.reset_stats();
        assert_eq!(evaluator.batch_row_histogram().next(), None);
        assert_eq!(evaluator.nn_positions(), 0);
        Ok(())
    }

    #[test]
    fn histogram_includes_slot_batches_larger_than_the_sync_workspace() -> Result<()> {
        use crate::inference::{InferenceBatch, InferenceSlots};
        let format = InputFormat::StmTokensV1;
        let mut backend = batch_fake(format);
        backend.slots = Some(InferenceSlots::new(2, move || Ok(batch_fake(format)))?);
        let mut evaluator = CachedEvaluator::with_batch_capacity(backend, 1, 2)?;
        let positions = batch_positions()?;
        let input = batch_buffer(format, &positions, &[0, 1])?;
        evaluator.evaluate_encoded_batch(
            input.view(),
            &mut [0.0; 2],
            &mut [0.0; 2 * MAX_MOVE_LABEL_NUM],
        )?;
        {
            let inference = evaluator.parallel_inference().unwrap();
            let mut batch = InferenceBatch::new(format, 8)?;
            for i in 0..8 {
                batch.inputs.push(&positions[i % positions.len()])?;
            }
            inference.cache.record(batch.inputs.view());
            inference.slots.submit(0, batch)?;
            let (_, result) = inference.slots.receive(0)?;
            result?;
        }
        assert_eq!(evaluator.batch_row_histogram().collect::<Vec<_>>(), [(2, 1), (8, 1)]);
        assert_eq!(evaluator.nn_positions(), 10);
        assert_eq!(
            evaluator
                .batch_row_histogram()
                .map(|(rows, calls)| rows as u64 * calls)
                .sum::<u64>(),
            evaluator.nn_positions()
        );
        Ok(())
    }

    #[test]
    fn batch_mixed_hits_misses_duplicates_and_counters() -> Result<()> {
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2_format()] {
            for enabled in [false, true] {
                let mut evaluator = CachedEvaluator::with_batch_capacity(batch_fake(format), 1, 8)?;
                let positions = noncolliding_batch_positions(evaluator.cache.as_deref().unwrap())?;
                assert_eq!(evaluator.duplicate_misses(), None);
                evaluator.set_count_duplicate_misses(enabled);
                let cache_bytes = evaluator.allocated_bytes();
                let batch_bytes = evaluator.batch_allocated_bytes();
                let seed = batch_buffer(format, &positions, &[0])?;
                evaluator.evaluate_encoded_batch(
                    seed.view(),
                    &mut [0.0],
                    &mut [0.0; MAX_MOVE_LABEL_NUM],
                )?;
                let input = batch_buffer(format, &positions, &[0, 1, 0, 2, 1])?;
                let mut values = [0.0; 5];
                let mut policy = vec![0.0; 5 * MAX_MOVE_LABEL_NUM];
                evaluator.evaluate_encoded_batch(input.view(), &mut values, &mut policy)?;
                assert_eq!(evaluator.inner.rows, [1, 3]);
                assert_eq!(evaluator.duplicate_misses(), enabled.then_some(1));
                assert_eq!(evaluator.nn_positions(), 4);
                assert_eq!(
                    evaluator.stats(),
                    CacheStats {
                        requests: 6,
                        nn_calls: 2,
                        hits: 2
                    }
                );
                for row in 0..5 {
                    assert_eq!(values[row], 0.25);
                    assert!(
                        policy[row * MAX_MOVE_LABEL_NUM..(row + 1) * MAX_MOVE_LABEL_NUM]
                            .iter()
                            .all(|&v| v == input_marker(input.view().row(row).unwrap()))
                    );
                }
                evaluator.evaluate_encoded_batch(input.view(), &mut values, &mut policy)?;
                assert_eq!(evaluator.inner.calls, 2);
                assert_eq!(evaluator.stats().hits, 7);
                assert_eq!(evaluator.batch_row_histogram().collect::<Vec<_>>(), [(1, 1), (3, 1)]);
                assert_eq!(evaluator.allocated_bytes(), cache_bytes);
                assert_eq!(evaluator.batch_allocated_bytes(), batch_bytes);
                evaluator.clear();
                assert_eq!(evaluator.nn_positions(), 0);
                assert_eq!(evaluator.stats(), CacheStats::default());
                evaluator.evaluate_encoded_batch(input.view(), &mut values, &mut policy)?;
                assert_eq!(evaluator.inner.rows, [1, 3, 5]);
                assert_eq!(evaluator.batch_row_histogram().collect::<Vec<_>>(), [(5, 1)]);
                assert_eq!(evaluator.duplicate_misses(), enabled.then_some(2));
            }
        }
        Ok(())
    }

    #[test]
    fn batch_errors_leave_outputs_and_cache_unchanged() -> Result<()> {
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2_format()] {
            for mib in [0, 1] {
                let mut evaluator =
                    CachedEvaluator::with_batch_capacity(batch_fake(format), mib, 8)?;
                let positions = match evaluator.cache.as_deref() {
                    Some(cache) => noncolliding_batch_positions(cache)?,
                    None => batch_positions()?,
                };
                let seed = batch_buffer(format, &positions, &[0])?;
                evaluator.evaluate_encoded_batch(
                    seed.view(),
                    &mut [0.0],
                    &mut [0.0; MAX_MOVE_LABEL_NUM],
                )?;
                let input = batch_buffer(format, &positions, &[0, 1])?;
                let mut values = [77.0; 2];
                let mut policy = vec![77.0; 2 * MAX_MOVE_LABEL_NUM];
                for failure in 0..3 {
                    evaluator.inner.fail = failure == 0;
                    evaluator.inner.invalid = failure == 1;
                    evaluator.inner.invalid_policy = failure == 2;
                    assert!(
                        evaluator
                            .evaluate_encoded_batch(input.view(), &mut values, &mut policy)
                            .is_err()
                    );
                    assert_eq!(values, [77.0; 2]);
                    assert!(policy.iter().all(|&v| v == 77.0));
                }
                evaluator.inner.fail = false;
                evaluator.inner.invalid = false;
                evaluator.inner.invalid_policy = false;
                evaluator.evaluate_encoded_batch(
                    seed.view(),
                    &mut [0.0],
                    &mut [0.0; MAX_MOVE_LABEL_NUM],
                )?;
                assert_eq!(evaluator.stats().hits, if mib == 0 { 0 } else { 1 });
                assert_eq!(evaluator.nn_positions(), if mib == 0 { 8 } else { 4 });
                assert_eq!(evaluator.stats().nn_calls, if mib == 0 { 5 } else { 4 });
                let calls = evaluator.inner.calls;
                assert!(
                    evaluator.evaluate_encoded_batch(input.view(), &mut [], &mut policy).is_err()
                );
                assert_eq!(evaluator.inner.calls, calls);
                assert!(
                    evaluator
                        .evaluate_encoded_batch(
                            batch_buffer(
                                if format == InputFormat::Basic {
                                    InputFormat::StmTokensV1
                                } else {
                                    InputFormat::Basic
                                },
                                &positions,
                                &[0]
                            )?
                            .view(),
                            &mut [77.0],
                            &mut [77.0; MAX_MOVE_LABEL_NUM]
                        )
                        .is_err()
                );
                evaluator.reset_stats();
                assert_eq!(evaluator.nn_positions(), 0);
            }
        }
        Ok(())
    }

    #[test]
    fn batch_collision_reads_hits_before_request_order_registration() -> Result<()> {
        let positions = batch_positions()?;
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2_format()] {
            let bytes = cache_struct_bytes()
                + match format {
                    InputFormat::Basic => {
                        (FEATURES1_SIZE + FEATURES2_SIZE) * size_of::<f32>()
                            + size_of::<Entry<BasicKey>>()
                    }
                    InputFormat::StmTokensV1 => size_of::<Entry<TokenKey>>(),
                    InputFormat::StmTokensV2(features) => {
                        size_of::<Entry<TokenRowKey>>() + features.row_len()
                    }
                };
            let mut evaluator = CachedEvaluator::with_batch_capacity(batch_fake(format), 1, 8)?;
            evaluator.cache = Some(Box::new(Cache::new(bytes, format)?));
            let seed = batch_buffer(format, &positions, &[0])?;
            evaluator.evaluate_encoded_batch(
                seed.view(),
                &mut [0.0],
                &mut [0.0; MAX_MOVE_LABEL_NUM],
            )?;
            let input = batch_buffer(format, &positions, &[1, 0, 2, 0])?;
            let mut values = [0.0; 4];
            let mut policy = vec![0.0; 4 * MAX_MOVE_LABEL_NUM];
            evaluator.evaluate_encoded_batch(input.view(), &mut values, &mut policy)?;
            assert_eq!(evaluator.inner.rows, [1, 2]);
            for row in 0..4 {
                assert_eq!(
                    policy[row * MAX_MOVE_LABEL_NUM],
                    input_marker(input.view().row(row).unwrap())
                );
            }
            let final_miss = batch_buffer(format, &positions, &[2])?;
            evaluator.evaluate_encoded_batch(
                final_miss.view(),
                &mut [0.0],
                &mut [0.0; MAX_MOVE_LABEL_NUM],
            )?;
            assert_eq!(evaluator.inner.calls, 2);
            assert_eq!(evaluator.stats().hits, 3);
        }
        Ok(())
    }

    /// 集合が 1 つで `ways` 枠だけの表を持つ cache の予算。
    fn single_set_bytes(format: InputFormat, ways: usize) -> usize {
        let used = if ways > 1 { size_of::<u64>() } else { 0 };
        cache_struct_bytes()
            + match format {
                InputFormat::Basic => {
                    (FEATURES1_SIZE + FEATURES2_SIZE) * size_of::<f32>()
                        + ways * (size_of::<Entry<BasicKey>>() + used)
                }
                InputFormat::StmTokensV1 => ways * (size_of::<Entry<TokenKey>>() + used),
                InputFormat::StmTokensV2(features) => {
                    ways * (size_of::<Entry<TokenRowKey>>() + used) + features.row_len()
                }
            }
    }

    #[test]
    fn set_associative_batches_keep_colliding_misses_and_evict_the_least_recent() -> Result<()> {
        let mut positions = batch_positions()?;
        let mut extra = Position::new();
        extra.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b B 1")?;
        positions.push(extra);
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2_format()] {
            let bytes = single_set_bytes(format, 3);
            let mut evaluator = CachedEvaluator::with_batch_capacity(batch_fake(format), 1, 8)?;
            let cache = Cache::with_ways(bytes, format, 3)?;
            assert_eq!(cache.bytes(), bytes);
            assert!(Cache::with_ways(bytes - 1, format, 3).is_err());
            evaluator.cache = Some(Box::new(cache));
            let run = |evaluator: &mut CachedEvaluator<BatchFake>, rows: &[usize]| -> Result<()> {
                let input = batch_buffer(format, &positions, rows)?;
                let mut values = vec![0.0; rows.len()];
                let mut policy = vec![0.0; rows.len() * MAX_MOVE_LABEL_NUM];
                evaluator.evaluate_encoded_batch(input.view(), &mut values, &mut policy)?;
                for row in 0..rows.len() {
                    assert_eq!(
                        policy[row * MAX_MOVE_LABEL_NUM],
                        input_marker(input.view().row(row).unwrap())
                    );
                }
                Ok(())
            };
            run(&mut evaluator, &[0])?;
            // 同じ集合の 2 つの miss と重複した miss は、別々の枠と同じ枠に入る。
            run(&mut evaluator, &[1, 0, 2, 1])?;
            run(&mut evaluator, &[0, 1, 2])?;
            assert_eq!(evaluator.inner.rows, [1, 3]);
            // 最も前に使った 0 を置き換え、1 と 2 は残る。
            run(&mut evaluator, &[3])?;
            run(&mut evaluator, &[1, 2, 3])?;
            assert_eq!(evaluator.inner.rows, [1, 3, 1]);
            run(&mut evaluator, &[0])?;
            assert_eq!(evaluator.inner.rows, [1, 3, 1, 1]);
            assert_eq!(evaluator.stats().hits, 1 + 3 + 3);
        }
        Ok(())
    }

    #[derive(Clone, Copy)]
    enum EncodedMode {
        Supported,
        Fail,
        BadValue,
        BadPolicy,
    }

    struct EncodedFake {
        format: InputFormat,
        scalar_calls: usize,
        encoded_calls: usize,
        mode: EncodedMode,
    }

    fn input_marker(input: EncodedInput<'_>) -> f32 {
        if let Some((first, second)) = input.basic() {
            first.iter().chain(second).sum()
        } else {
            input.tokens().unwrap().iter().map(|&value| f32::from(value)).sum()
        }
    }

    impl Evaluator for EncodedFake {
        fn input_format(&self) -> Option<InputFormat> {
            Some(self.format)
        }

        fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
            self.scalar_calls += 1;
            let mut input = crate::InputBuffer::new(self.format)?;
            logits.fill(input_marker(input.encode(position)?));
            Ok(0.25)
        }

        fn evaluate_encoded(
            &mut self,
            input: EncodedInput<'_>,
            logits: &mut [f32],
        ) -> Result<Option<f32>> {
            self.encoded_calls += 1;
            ensure!(input.format() == self.format, "incorrect encoded input format");
            match self.mode {
                EncodedMode::Fail => anyhow::bail!("encoded backend failed"),
                EncodedMode::Supported | EncodedMode::BadValue | EncodedMode::BadPolicy => {
                    logits.fill(if matches!(self.mode, EncodedMode::BadPolicy) {
                        f32::NAN
                    } else {
                        input_marker(input)
                    });
                    Ok(Some(if matches!(self.mode, EncodedMode::BadValue) {
                        1.25
                    } else {
                        0.25
                    }))
                }
            }
        }
    }

    fn encoded_fake(format: InputFormat, mode: EncodedMode) -> EncodedFake {
        EncodedFake {
            format,
            scalar_calls: 0,
            encoded_calls: 0,
            mode,
        }
    }

    #[test]
    fn encoded_miss_hit_ply_clear_and_off_preserve_scalar_contract() -> Result<()> {
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2_format()] {
            let position = position();
            let mut input = crate::InputBuffer::new(format)?;
            let expected = input_marker(input.encode(&position)?);
            let mut evaluator =
                CachedEvaluator::new(encoded_fake(format, EncodedMode::Supported), 1)?;
            let bytes = evaluator.allocated_bytes();
            let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
            for _ in 0..2 {
                assert_eq!(evaluator.evaluate(&position, &mut logits)?, 0.25);
                assert!(logits.iter().all(|&value| value == expected));
            }
            let mut later = Position::new();
            later.set_sfen(&position.to_sfen().replace(" 1", " 37"))?;
            evaluator.evaluate(&later, &mut logits)?;
            assert_eq!(evaluator.inner.encoded_calls, 1);
            assert_eq!(evaluator.inner.scalar_calls, 0);
            assert_eq!(evaluator.stats().hits, 2);
            evaluator.clear();
            evaluator.evaluate(&position, &mut logits)?;
            assert_eq!(evaluator.inner.encoded_calls, 2);
            assert_eq!(evaluator.allocated_bytes(), bytes);

            let mut off = CachedEvaluator::new(encoded_fake(format, EncodedMode::Supported), 0)?;
            for _ in 0..2 {
                off.evaluate(&position, &mut logits)?;
            }
            assert_eq!(off.batch_row_histogram().collect::<Vec<_>>(), [(1, 2)]);
            assert_eq!(off.inner.scalar_calls, 2);
            assert_eq!(off.inner.encoded_calls, 0);
        }
        Ok(())
    }

    #[test]
    fn encoded_errors_and_invalid_outputs_never_fall_back_or_cache() -> Result<()> {
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2_format()] {
            for mode in [
                EncodedMode::Fail,
                EncodedMode::BadValue,
                EncodedMode::BadPolicy,
            ] {
                let mut evaluator = CachedEvaluator::new(encoded_fake(format, mode), 1)?;
                let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
                for _ in 0..2 {
                    assert!(evaluator.evaluate(&position(), &mut logits).is_err());
                }
                assert_eq!(evaluator.inner.encoded_calls, 2);
                assert_eq!(evaluator.inner.scalar_calls, 0);
                assert_eq!(evaluator.stats().hits, 0);
                evaluator.inner.mode = EncodedMode::Supported;
                evaluator.evaluate(&position(), &mut logits)?;
                evaluator.evaluate(&position(), &mut logits)?;
                assert_eq!(evaluator.inner.encoded_calls, 3);
                assert_eq!(evaluator.stats().hits, 1);
            }
        }
        let mut evaluator = encoded_fake(InputFormat::Basic, EncodedMode::Supported);
        let mut buffer = crate::InputBuffer::new(InputFormat::StmTokensV1)?;
        let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
        assert!(evaluator.evaluate_encoded(buffer.encode(&position())?, &mut logits).is_err());
        assert_eq!(evaluator.scalar_calls, 0);
        Ok(())
    }

    fn basic_table(bytes: usize) -> Result<Table<BasicKey>> {
        let Cache::Basic(table) = Cache::new(bytes, InputFormat::Basic)? else {
            unreachable!()
        };
        Ok(table)
    }

    fn position() -> Position {
        let mut p = Position::new();
        p.set_hirate();
        p
    }

    struct RowFake {
        format: InputFormat,
        calls: usize,
    }
    impl Evaluator for RowFake {
        fn input_format(&self) -> Option<InputFormat> {
            Some(self.format)
        }

        fn evaluate(&mut self, pos: &Position, logits: &mut [f32]) -> Result<f32> {
            self.calls += 1;
            logits.fill(0.0);
            Ok(pos.game_ply().clamp(0, 1000) as f32 / 1000.0)
        }
    }

    #[test]
    fn token_row_key_holds_plies_to_draw_only_near_the_limit() -> Result<()> {
        let attacks_only = InputFormat::StmTokensV2(crate::TokenFeatures {
            attacks: true,
            position: None,
        });
        for (format, plies, misses) in [
            (v2_format(), [1, 37, 461, 462, 463, 512, 600], 3),
            (attacks_only, [1, 37, 461, 462, 463, 512, 600], 1),
            (InputFormat::StmTokensV1, [1, 37, 461, 462, 463, 512, 600], 1),
        ] {
            let mut evaluator = CachedEvaluator::new(RowFake { format, calls: 0 }, 1)?;
            let mut logits = vec![0.0; MAX_MOVE_LABEL_NUM];
            let mut values = Vec::new();
            for ply in plies {
                let mut pos = Position::new();
                pos.set_sfen(&format!("4k4/9/9/9/9/9/9/9/4K4 b G {ply}"))?;
                values.push(evaluator.evaluate(&pos, &mut logits)?);
            }
            // 引き分けまで 50 手以上残る手数は同じ入力になり、最初の結果を返す。
            assert_eq!(evaluator.inner.calls, misses, "{format:?}");
            assert_eq!(values[1], values[0]);
            if misses == 3 {
                assert_ne!(values[3], values[4]);
                assert_eq!(values[5], values[6]);
            }
        }
        Ok(())
    }

    #[test]
    fn basic_key_matches_kings_fixture() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let mut expected = [0; KEY_WORDS];
        for (word, bits) in [
            (9, 0x800000000),
            (27, 0x6010180),
            (35, 0xc000000000000000),
            (36, 0x30080),
            (48, 0x40000000000),
            (66, 0x602018000),
            (75, 0x30100c0),
        ] {
            expected[word] = bits;
        }
        let mut cache = basic_table(1024 * 1024)?;
        assert_eq!(cache.key(&pos), expected);
        Ok(())
    }
}
