use rshogi_core::movegen::{MAX_MOVES, MoveList, generate_legal_all};

use super::super::{CachedEvaluator, PolicyStorage};
use super::*;
use crate::features::make_move_label;
use crate::{EncodedInput, InputBatchBuffer};

struct Marked {
    format: InputFormat,
    batches: Vec<usize>,
    fail: bool,
}

fn marked(format: InputFormat) -> Marked {
    Marked {
        format,
        batches: Vec::new(),
        fail: false,
    }
}

fn fill(input: EncodedInput<'_>, logits: &mut [f32]) -> f32 {
    let marker: f32 = if let Some((first, second)) = input.basic() {
        first.iter().chain(second).sum()
    } else {
        input.tokens().unwrap().iter().map(|&token| f32::from(token)).sum()
    };
    for (index, logit) in logits.iter_mut().enumerate() {
        *logit = marker * 0.001 + index as f32 * 0.01;
    }
    (marker * 0.37).fract()
}

impl Evaluator for Marked {
    fn input_format(&self) -> Option<InputFormat> {
        Some(self.format)
    }
    fn encoded_batch_capacity(&self) -> Option<usize> {
        Some(8)
    }
    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        ensure!(!self.fail, "backend failed");
        let mut input = InputBuffer::new(self.format)?;
        Ok(fill(input.encode(position)?, logits))
    }
    fn evaluate_encoded_batch(
        &mut self,
        input: EncodedBatch<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        self.batches.push(input.len());
        for (row, (value, policy)) in values
            .iter_mut()
            .zip(policies.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0)
            .enumerate()
        {
            *value = fill(input.row(row).unwrap(), policy);
        }
        ensure!(!self.fail, "backend failed");
        Ok(())
    }
}

fn positions() -> Result<Vec<Position>> {
    [
        "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
        "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
        "4k4/9/9/9/9/9/9/9/4K4 b R2P 1",
        "4k4/9/9/9/9/9/9/9/4K4 w 2r2b4g4s4n4l18p 1",
    ]
    .iter()
    .map(|sfen| {
        let mut position = Position::new();
        position.set_sfen(sfen)?;
        Ok(position)
    })
    .collect()
}

fn legal_labels(position: &Position) -> Vec<usize> {
    let mut legal = MoveList::new();
    generate_legal_all(position, &mut legal);
    legal.iter().map(|&mv| make_move_label(mv, position.side_to_move())).collect()
}

fn direct(format: InputFormat, position: &Position) -> Result<(f32, Vec<f32>)> {
    let mut logits = vec![0.0; MAX_MOVE_LABEL_NUM];
    let value = marked(format).evaluate(position, &mut logits)?;
    Ok((value, logits))
}

fn assert_legal_bits(labels: &[usize], want: &[f32], got: &[f32]) {
    for &label in labels {
        assert_eq!(want[label].to_bits(), got[label].to_bits());
    }
}

#[test]
fn lookup_without_inference_reads_both_storage_and_input_formats() -> Result<()> {
    let pos = &positions()?[0];
    let labels = legal_labels(pos);
    for format in [InputFormat::Basic, InputFormat::StmTokensV1] {
        for storage in [PolicyStorage::FullPolicy, PolicyStorage::LegalMoves] {
            let mut evaluator = CachedEvaluator::with_storage(marked(format), 1, storage)?;
            let mut buffer = InputBuffer::new(format)?;
            let input = buffer.encode(pos)?;
            let mut logits = vec![0.0; MAX_MOVE_LABEL_NUM];
            assert_eq!(evaluator.lookup_cached_legal(input, &labels, &mut logits)?, None);
            assert_eq!(evaluator.stats().requests, 0);
            let value = evaluator.evaluate_legal(pos, &labels, &mut logits)?;
            let expected = logits.clone();
            logits.fill(f32::NAN);
            let hit = evaluator.lookup_cached_legal(input, &labels, &mut logits)?.unwrap();
            assert_eq!(hit.to_bits(), value.to_bits());
            assert_legal_bits(&labels, &expected, &logits);
            assert_eq!(evaluator.stats().requests, 2);
            assert_eq!(evaluator.stats().hits, 1);
            assert_eq!(evaluator.nn_positions(), 1);
        }
    }
    Ok(())
}

#[test]
fn scalar_hits_return_backend_bits_at_legal_labels_for_both_formats() -> Result<()> {
    for format in [InputFormat::Basic, InputFormat::StmTokensV1] {
        let mut evaluator =
            CachedEvaluator::with_storage(marked(format), 1, PolicyStorage::LegalMoves)?;
        assert!(evaluator.allocated_bytes() <= 1024 * 1024);
        assert!(evaluator.allocated_bytes() > 1000 * 1024);
        let positions = positions()?;
        for round in 0..2 {
            for position in &positions {
                let labels = legal_labels(position);
                let (value, want) = direct(format, position)?;
                let mut logits = vec![f32::NAN; MAX_MOVE_LABEL_NUM];
                let got = evaluator.evaluate_legal(position, &labels, &mut logits)?;
                assert_eq!(got.to_bits(), value.to_bits());
                assert_legal_bits(&labels, &want, &logits);
                assert!(logits.iter().all(|logit| logit.is_finite()));
                if round == 1 {
                    for (label, &logit) in logits.iter().enumerate() {
                        assert!(labels.contains(&label) || logit == 0.0);
                    }
                }
            }
        }
        let stats = evaluator.stats();
        assert_eq!((stats.requests, stats.nn_calls, stats.hits), (8, 4, 4));
        assert_eq!(evaluator.nn_positions(), 4);
        evaluator.clear();
        let labels = legal_labels(&positions[0]);
        let mut logits = vec![0.0; MAX_MOVE_LABEL_NUM];
        evaluator.evaluate_legal(&positions[0], &labels, &mut logits)?;
        assert_eq!(evaluator.stats().nn_calls, 1);
    }
    Ok(())
}

#[test]
fn different_label_sequences_and_full_output_requests_do_not_reuse_entries() -> Result<()> {
    let format = InputFormat::StmTokensV1;
    let mut evaluator =
        CachedEvaluator::with_storage(marked(format), 1, PolicyStorage::LegalMoves)?;
    let position = &positions()?[0];
    let labels = legal_labels(position);
    let (_, want) = direct(format, position)?;
    let mut logits = vec![0.0; MAX_MOVE_LABEL_NUM];
    evaluator.evaluate_legal(position, &labels, &mut logits)?;
    let mut reversed = labels.clone();
    reversed.reverse();
    for other in [&reversed[..], &labels[1..], &[][..]] {
        let calls = evaluator.stats().nn_calls;
        evaluator.evaluate_legal(position, other, &mut logits)?;
        assert_eq!(evaluator.stats().nn_calls, calls + 1);
        assert_legal_bits(other, &want, &logits);
    }
    let calls = evaluator.stats().nn_calls;
    for _ in 0..2 {
        evaluator.evaluate(position, &mut logits)?;
        assert_eq!(logits, want);
    }
    assert_eq!(evaluator.stats().nn_calls, calls + 2);
    assert!(evaluator.evaluate_legal(position, &[MAX_MOVE_LABEL_NUM], &mut logits).is_err());
    evaluator.inner.fail = true;
    assert!(evaluator.evaluate_legal(position, &reversed[1..], &mut logits).is_err());
    evaluator.inner.fail = false;
    let calls = evaluator.stats().nn_calls;
    evaluator.evaluate_legal(position, &reversed[1..], &mut logits)?;
    assert_eq!(evaluator.stats().nn_calls, calls + 1);
    Ok(())
}

#[test]
fn default_storage_forwards_legal_requests_to_the_full_output_cache() -> Result<()> {
    let format = InputFormat::StmTokensV1;
    let position = &positions()?[0];
    let labels = legal_labels(position);
    let mut full = CachedEvaluator::new(marked(format), 1)?;
    let mut legal = CachedEvaluator::new(marked(format), 1)?;
    let mut want = vec![0.0; MAX_MOVE_LABEL_NUM];
    let mut got = vec![0.0; MAX_MOVE_LABEL_NUM];
    for _ in 0..2 {
        let value = full.evaluate(position, &mut want)?;
        assert_eq!(legal.evaluate_legal(position, &labels, &mut got)?, value);
        assert_eq!(want, got);
        assert_eq!(full.stats(), legal.stats());
    }
    assert_eq!(full.allocated_bytes(), legal.allocated_bytes());
    Ok(())
}

fn token_key(seed: u32) -> TokenKey {
    let mut key = [0; tokens::TOKEN_COUNT];
    key[..4].copy_from_slice(&seed.to_le_bytes());
    key[92..].copy_from_slice(&(!seed).to_le_bytes());
    key
}

fn entry_labels(seed: u32) -> Vec<usize> {
    let moves = 1 + (seed as usize * 37) % 200;
    (0..moves)
        .map(|index| (index * 7 + seed as usize) % MAX_MOVE_LABEL_NUM)
        .collect()
}

fn entry_logit(seed: u32, index: usize) -> f32 {
    seed as f32 + index as f32 * 0.5
}

#[test]
fn ring_overwrites_oldest_entries_and_never_returns_a_damaged_one() -> Result<()> {
    let mut ring = Ring::<TokenKey>::new(64 * 1024, 1)?;
    let capacity = ring.words.len() as u64;
    let mut stored = Vec::new();
    for seed in 0..2000u32 {
        let labels = entry_labels(seed);
        let key = token_key(seed);
        let mut logits = [0.0; MAX_MOVE_LABEL_NUM];
        for (index, &label) in labels.iter().enumerate() {
            logits[label] = entry_logit(seed, index);
        }
        ring.store(key_hash(&key), &key, &labels, seed as f32 / 1e6, &logits);
        let start = ring.head - Ring::<TokenKey>::entry_words(labels.len()) as u64;
        stored.push((key, labels, start));
        for (previous, (key, labels, start)) in stored.iter().enumerate() {
            let previous = previous as u32;
            let found = ring.lookup(key_hash(key), key, labels);
            let intact = start + capacity >= ring.head;
            assert!(found.is_none() || intact);
            assert!(found.is_some() || previous != seed);
            if let Some(start) = found {
                let mut output = vec![f32::NAN; MAX_MOVE_LABEL_NUM];
                assert_eq!(
                    ring.read(start, labels, &mut output).to_bits(),
                    (previous as f32 / 1e6).to_bits()
                );
                for (index, &label) in labels.iter().enumerate() {
                    assert_eq!(output[label].to_bits(), entry_logit(previous, index).to_bits());
                    output[label] = 0.0;
                }
                assert!(output.iter().all(|&logit| logit == 0.0));
            }
        }
    }
    assert!(ring.head > capacity * 4);
    ring.clear();
    let labels = entry_labels(1999);
    assert!(ring.lookup(key_hash(&token_key(1999)), &token_key(1999), &labels).is_none());
    let oversized = vec![0; ring.words.len()];
    ring.store(
        key_hash(&token_key(0)),
        &token_key(0),
        &oversized,
        0.5,
        &[0.0; MAX_MOVE_LABEL_NUM],
    );
    assert_eq!(ring.head, 0);
    assert!(Ring::<TokenKey>::new(64, 1).is_err());
    Ok(())
}

#[test]
fn ring_buckets_reuse_the_same_key_then_free_then_the_oldest_write() -> Result<()> {
    let mut ring = Ring::<TokenKey> {
        words: zeroed(64 * 1024)?,
        index: zeroed(2)?,
        ways: 2,
        head: 0,
        key: PhantomData,
    };
    let labels = entry_labels(0);
    let logits = [0.25; MAX_MOVE_LABEL_NUM];
    let held = |ring: &Ring<TokenKey>| {
        (0..4u32)
            .filter(|&seed| {
                ring.lookup(key_hash(&token_key(seed)), &token_key(seed), &labels).is_some()
            })
            .collect::<Vec<_>>()
    };
    ring.store(key_hash(&token_key(0)), &token_key(0), &labels, 0.5, &logits);
    ring.store(key_hash(&token_key(1)), &token_key(1), &labels, 0.5, &logits);
    assert_eq!(held(&ring), [0, 1]);
    ring.store(key_hash(&token_key(0)), &token_key(0), &labels, 0.5, &logits);
    assert_eq!(held(&ring), [0, 1]);
    ring.store(key_hash(&token_key(2)), &token_key(2), &labels, 0.5, &logits);
    assert_eq!(held(&ring), [0, 2]);
    ring.store(key_hash(&token_key(3)), &token_key(3), &labels, 0.5, &logits);
    assert_eq!(held(&ring), [2, 3]);
    Ok(())
}

#[test]
fn ring_ways_never_return_damaged_entries_and_lose_fewer_to_index_collisions() -> Result<()> {
    let labels: Vec<_> = (0..80).collect();
    let logits = [0.25; MAX_MOVE_LABEL_NUM];
    let mut held = Vec::new();
    for ways in [1, 8] {
        let mut ring = Ring::<TokenKey>::new(256 * 1024, ways)?;
        assert_eq!(ring.index.len() % ways, 0);
        assert!(ring.heap_bytes() <= 256 * 1024);
        let count = 4000u32;
        for seed in 0..count {
            let mut logits = logits;
            logits[0] = seed as f32;
            ring.store(
                key_hash(&token_key(seed)),
                &token_key(seed),
                &labels,
                seed as f32 / 1e6,
                &logits,
            );
        }
        let mut found = 0;
        for seed in 0..count {
            if let Some(start) = ring.lookup(key_hash(&token_key(seed)), &token_key(seed), &labels)
            {
                let mut output = [0.0; MAX_MOVE_LABEL_NUM];
                assert_eq!(ring.read(start, &labels, &mut output), seed as f32 / 1e6);
                assert_eq!(output[0], seed as f32);
                found += 1;
            }
        }
        held.push(found);
    }
    assert!(held[1] > held[0], "{held:?}");
    Ok(())
}

#[test]
fn same_budget_holds_many_more_entries_than_full_policy_rows() -> Result<()> {
    let bytes = 1024 * 1024;
    let full_rows = bytes / (tokens::TOKEN_COUNT + (MAX_MOVE_LABEL_NUM + 2) * 4);
    let mut ring = Ring::<TokenKey>::new(bytes, 1)?;
    assert!(ring.heap_bytes() <= bytes);
    let labels: Vec<_> = (0..80).collect();
    let logits = [0.25; MAX_MOVE_LABEL_NUM];
    let count = 1500;
    for seed in 0..count {
        ring.store(key_hash(&token_key(seed)), &token_key(seed), &labels, 0.5, &logits);
    }
    let held = (0..count).filter(|&seed| {
        ring.lookup(key_hash(&token_key(seed)), &token_key(seed), &labels).is_some()
    });
    assert!(held.count() > full_rows * 8);
    Ok(())
}

fn batch(
    format: InputFormat,
    positions: &[Position],
    rows: &[usize],
) -> Result<(InputBatchBuffer, Vec<usize>)> {
    let mut input = InputBatchBuffer::new(format, rows.len().max(1))?;
    let mut labels = vec![LegalLabels::END; rows.len() * MAX_MOVES];
    for (row, &index) in rows.iter().enumerate() {
        input.push(&positions[index])?;
        let legal = legal_labels(&positions[index]);
        labels[row * MAX_MOVES..row * MAX_MOVES + legal.len()].copy_from_slice(&legal);
    }
    Ok((input, labels))
}

fn run_batch(
    evaluator: &mut CachedEvaluator<Marked>,
    positions: &[Position],
    rows: &[usize],
) -> Result<()> {
    let format = evaluator.inner.format;
    let (input, labels) = batch(format, positions, rows)?;
    let mut values = vec![f32::NAN; rows.len()];
    let mut policies = vec![f32::NAN; rows.len() * MAX_MOVE_LABEL_NUM];
    evaluator.evaluate_encoded_batch_legal(
        input.view(),
        LegalLabels::new(&labels, MAX_MOVES)?,
        &mut values,
        &mut policies,
    )?;
    assert!(policies.iter().all(|logit| logit.is_finite()));
    for (row, &index) in rows.iter().enumerate() {
        let (value, want) = direct(format, &positions[index])?;
        assert_eq!(values[row].to_bits(), value.to_bits());
        assert_legal_bits(
            &legal_labels(&positions[index]),
            &want,
            &policies[row * MAX_MOVE_LABEL_NUM..(row + 1) * MAX_MOVE_LABEL_NUM],
        );
    }
    Ok(())
}

#[test]
fn batch_mixes_hits_misses_and_duplicates_and_keeps_outputs_on_failure() -> Result<()> {
    for format in [InputFormat::Basic, InputFormat::StmTokensV1] {
        let positions = positions()?;
        let mut evaluator = CachedEvaluator::with_batch_capacity_and_storage(
            marked(format),
            1,
            4,
            PolicyStorage::LegalMoves,
        )?;
        evaluator.set_count_duplicate_misses(true);
        run_batch(&mut evaluator, &positions, &[0, 1])?;
        run_batch(&mut evaluator, &positions, &[1, 2, 0, 2])?;
        run_batch(&mut evaluator, &positions, &[2, 0, 1])?;
        run_batch(&mut evaluator, &positions, &[])?;
        assert_eq!(evaluator.inner.batches, [2, 2]);
        assert_eq!(evaluator.duplicate_misses(), Some(1));
        let stats = evaluator.stats();
        assert_eq!((stats.requests, stats.nn_calls, stats.hits), (9, 2, 5));
        assert_eq!(evaluator.nn_positions(), 4);

        evaluator.inner.fail = true;
        let (input, labels) = batch(format, &positions, &[0, 3])?;
        let mut values = [7.0; 2];
        let mut policies = vec![9.0; 2 * MAX_MOVE_LABEL_NUM];
        assert!(
            evaluator
                .evaluate_encoded_batch_legal(
                    input.view(),
                    LegalLabels::new(&labels, MAX_MOVES)?,
                    &mut values,
                    &mut policies,
                )
                .is_err()
        );
        let short = LegalLabels::new(&labels[..MAX_MOVES], MAX_MOVES)?;
        assert!(
            evaluator
                .evaluate_encoded_batch_legal(input.view(), short, &mut values, &mut policies)
                .is_err()
        );
        assert!(values.iter().all(|&value| value == 7.0));
        assert!(policies.iter().all(|&logit| logit == 9.0));
        evaluator.inner.fail = false;
        evaluator.inner.batches.clear();
        run_batch(&mut evaluator, &positions, &[0, 3])?;
        assert_eq!(evaluator.inner.batches, [1]);

        let (input, _) = batch(format, &positions, &[0, 1])?;
        let mut full = vec![0.0; 2 * MAX_MOVE_LABEL_NUM];
        evaluator.evaluate_encoded_batch(input.view(), &mut values, &mut full)?;
        assert_eq!(evaluator.inner.batches, [1, 2]);
        assert_eq!(full[..MAX_MOVE_LABEL_NUM], direct(format, &positions[0])?.1);
    }
    Ok(())
}

#[test]
fn batch_reads_hits_before_misses_overwrite_their_entries() -> Result<()> {
    let format = InputFormat::StmTokensV1;
    let positions = positions()?;
    let mut table = LegalTable::<TokenKey>::new(size_of::<LegalCache>() + 1000, format, 1)?;
    let entry = Ring::<TokenKey>::entry_words(legal_labels(&positions[0]).len());
    assert!(table.rings[0].words.len() < entry * 4);
    let mut state = BatchState::<TokenKey>::new(format, 5)?;
    let mut inner = marked(format);
    let mut stats = CacheStats::default();
    let mut nn_positions = 0;
    for (rows, hits) in [(&[0][..], 0), (&[0, 1, 1, 1, 1][..], 1)] {
        let (input, labels) = batch(format, &positions, rows)?;
        let mut values = vec![f32::NAN; rows.len()];
        let mut policies = vec![f32::NAN; rows.len() * MAX_MOVE_LABEL_NUM];
        table.evaluate_batch(
            &mut state,
            &mut inner,
            input.view(),
            LegalLabels::new(&labels, MAX_MOVES)?,
            (&mut values, &mut policies),
            (&mut stats, &mut nn_positions, None),
        )?;
        assert_eq!(stats.hits, hits);
        let (value, want) = direct(format, &positions[0])?;
        assert_eq!(values[0].to_bits(), value.to_bits());
        assert_legal_bits(&legal_labels(&positions[0]), &want, &policies[..MAX_MOVE_LABEL_NUM]);
    }
    assert!(table.rings[0].head > table.rings[0].words.len() as u64);
    let mut input = InputBuffer::new(format)?;
    let key = TokenKey::from_input(input.encode(&positions[0])?)?;
    assert!(
        table.rings[0]
            .lookup(key_hash(&*key), &key, &legal_labels(&positions[0]))
            .is_none()
    );
    Ok(())
}

#[test]
fn label_rows_end_at_the_marker_or_the_full_width() -> Result<()> {
    let end = LegalLabels::END;
    let labels = [3, 4, end, 9, 5, 6, 7, 8, end, 0, 0, 0];
    let rows = LegalLabels::new(&labels, 4)?;
    assert_eq!(rows.row(0), Some(&[3, 4][..]));
    assert_eq!(rows.row(1), Some(&[5, 6, 7, 8][..]));
    assert_eq!(rows.row(2), Some(&[][..]));
    assert_eq!(rows.row(3), None);
    assert!(LegalLabels::new(&labels, 5).is_err());
    assert!(LegalLabels::new(&labels, 0).is_err());
    Ok(())
}

#[test]
fn shards_keep_the_budget_and_exact_legal_labels() -> Result<()> {
    let format = InputFormat::StmTokensV1;
    let positions = positions()?;
    let (input, _) = batch(format, &positions, &[0, 1])?;
    let mut table = LegalTable::<TokenKey>::new(1024 * 1024, format, 4)?;
    assert!(table.bytes <= 1024 * 1024);
    assert!(table.bytes > 1024 * 1023);
    assert!(table.rings.len() > 1);
    let row = input.view().row(0).unwrap();
    let other = input.view().row(1).unwrap();
    let mut logits = vec![0.0; MAX_MOVE_LABEL_NUM];
    logits[2] = 7.0;
    let labels = [2, 1];
    {
        let shards = ParallelLegal::new(&mut table);
        shards.store(row, &labels, 0.25, &logits)?;
        assert!(shards.contains(row, &labels)?);
        assert!(!shards.contains(row, &[1, 2])?);
        assert!(!shards.contains(other, &labels)?);
        if cfg!(feature = "legal-cache-single-lock") {
            assert_eq!(shards.locks.len(), 1);
            assert_eq!(shards.locks[0].lock().unwrap().len(), shards.count);
        } else {
            assert_eq!(shards.locks.len(), shards.count);
            let key = TokenKey::from_input(row)?;
            let index = shard(key_hash(&*key), shards.count);
            let _guard = shards.locks[index].lock().unwrap();
            assert!(shards.locks[(index + 1) % shards.count].try_lock().is_ok());
        }
    }
    assert_eq!(table.lookup(row, &labels, &mut logits)?, Some(0.25));
    assert_eq!(logits[2], 7.0);
    table.clear();
    assert_eq!(table.lookup(row, &labels, &mut logits)?, None);
    Ok(())
}

#[test]
fn shards_keep_the_budget_for_every_input_format() -> Result<()> {
    fn actual<K>(table: &LegalTable<K>) -> (usize, usize) {
        let heap = table
            .rings
            .iter()
            .map(|ring| {
                ring.words.capacity() * size_of::<u32>() + ring.index.capacity() * size_of::<u64>()
            })
            .sum::<usize>();
        let bytes = size_of::<LegalCache>() + table.input.allocated_bytes()
            - size_of::<InputBuffer>()
            + std::mem::size_of_val(&*table.rings)
            + heap;
        (table.rings.len(), bytes)
    }
    let v2 = InputFormat::StmTokensV2(crate::TokenFeatures {
        attacks: true,
        position: Some(crate::PositionRules::default()),
    });
    for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2] {
        for mib in [1, 8] {
            let bytes = mib * 1024 * 1024;
            let cache = LegalCache::with_ways(bytes, format, 1)?;
            let (count, allocated) = match &cache {
                LegalCache::Basic(table) => actual(table),
                LegalCache::Tokens(table) => actual(table),
                LegalCache::TokenRows(table) => actual(table),
            };
            assert_eq!(cache.bytes(), allocated);
            assert_eq!(count, if mib == 1 { 15 } else { 64 });
            assert!((bytes - count * 4..=bytes).contains(&cache.bytes()));
        }
    }
    Ok(())
}
