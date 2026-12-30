//! PSV の読み取り、モデル別の推論、入力順の出力を並行して行う。

use std::io::BufRead;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use rshogi_dl::{Evaluator, InputBatchBuffer, InputFormat};

use super::conversion::{ArchiveSource, Labeling, read_row};
use super::*;

#[derive(Default, Clone, Copy)]
struct Phase {
    work: Duration,
    wait: Duration,
}

impl Phase {
    fn measure<T>(&mut self, enabled: bool, work: impl FnOnce() -> T) -> T {
        let start = enabled.then(Instant::now);
        let result = work();
        if let Some(start) = start {
            self.work += start.elapsed();
        }
        result
    }
}

const GROUP_SIZE: usize = 4;
const GROUPS: usize = 3;

struct Batch {
    model: usize,
    range: std::ops::Range<usize>,
}

struct Chunk {
    input: InputBatchBuffer,
    error: Option<anyhow::Error>,
}

#[derive(Default)]
struct Block {
    rows: Vec<PackedSfenValue>,
    positions: Vec<Position>,
    decoded: Vec<Result<PsvTarget>>,
    targets: Vec<PsvTarget>,
    legal: Vec<MoveList>,
    model_rows: Vec<Vec<usize>>,
    counts: Vec<u64>,
    batches: Vec<Batch>,
}

impl Block {
    fn read(
        &mut self,
        input: &mut impl BufRead,
        source: &ArchiveSource<'_>,
        start: u64,
        limit: usize,
        stdin: bool,
    ) -> Result<()> {
        self.rows.clear();
        self.targets.clear();
        for offset in 0..limit {
            if stdin && input.fill_buf()?.is_empty() {
                break;
            }
            let number = start + offset as u64;
            let row = match read_row(input, number, source.path) {
                Ok(row) => row,
                Err(error) => {
                    if !stdin {
                        self.decode_file(start, source.score_label)?;
                    }
                    return Err(error);
                }
            };
            self.rows.push(row);
            if stdin {
                // 次の行が届かなくても、受け取った行の復号エラーを返す。
                if self.positions.len() <= offset {
                    self.positions.push(Position::new());
                }
                self.targets.push(decode_row(
                    &mut self.positions[offset],
                    number,
                    row,
                    source.score_label,
                    None,
                )?);
            }
        }
        if !stdin {
            self.decode_file(start, source.score_label)?;
        }
        Ok(())
    }

    fn decode_file(&mut self, start: u64, label: ScoreLabel) -> Result<()> {
        if self.positions.len() < self.rows.len() {
            self.positions.resize_with(self.rows.len(), Position::new);
        }
        self.positions
            .par_iter_mut()
            .zip(&self.rows)
            .enumerate()
            .map(|(i, (pos, &row))| decode_row(pos, start + i as u64, row, label, None))
            .collect_into_vec(&mut self.decoded);
        for target in self.decoded.drain(..) {
            self.targets.push(target?);
        }
        Ok(())
    }

    fn prepare(
        &mut self,
        routes: &[(Condition, usize)],
        formats: &[InputFormat],
        batch_size: usize,
    ) -> Result<()> {
        let n = self.rows.len();
        if self.legal.len() < n {
            self.legal.resize_with(n, MoveList::new);
        }
        if let Some(error) = self
            .targets
            .par_iter()
            .zip(&self.positions)
            .zip(&mut self.legal)
            .map(|((target, pos), moves)| target.generate_moves(pos, moves))
            .find_first(Result::is_err)
        {
            error?;
        }
        self.counts.clear();
        self.counts.resize(routes.len() + 1, 0);
        self.model_rows.resize_with(formats.len(), Vec::new);
        for rows in &mut self.model_rows {
            rows.clear();
        }
        for i in 0..n {
            if self.legal[i].is_empty() {
                continue;
            }
            let (slot, model) = select_route(routes, &self.positions[i], &self.targets[i]);
            self.counts[slot] += 1;
            self.model_rows[model].push(i);
        }
        self.batches.clear();
        for (model, rows) in self.model_rows.iter().enumerate() {
            for (part, batch) in rows.chunks(batch_size).enumerate() {
                let start = part * batch_size;
                self.batches.push(Batch {
                    model,
                    range: start..start + batch.len(),
                });
            }
        }
        Ok(())
    }

    fn indices(&self, batch: &Batch) -> &[usize] {
        &self.model_rows[batch.model][batch.range.clone()]
    }
}

#[derive(Default)]
struct Group {
    chunks: Vec<Chunk>,
    used: usize,
    start: usize,
    logits: Vec<f32>,
    error: Option<anyhow::Error>,
}

impl Group {
    fn prepare(
        &mut self,
        block: &Block,
        start: usize,
        formats: &[InputFormat],
        capacity: usize,
    ) -> Result<()> {
        self.start = start;
        let batches = &block.batches[start..block.batches.len().min(start + GROUP_SIZE)];
        self.used = 0;
        for batch in batches {
            let format = formats[batch.model];
            // 未使用の末尾に別形式の領域を残し、振り分けが変わっても再利用する。
            let index = match self.chunks[self.used..]
                .iter()
                .position(|c| c.input.view().format() == format)
            {
                Some(i) => self.used + i,
                None => {
                    self.chunks.push(Chunk {
                        input: InputBatchBuffer::new(format, capacity)?,
                        error: None,
                    });
                    self.chunks.len() - 1
                }
            };
            self.chunks.swap(self.used, index);
            self.used += 1;
        }
        self.chunks[..self.used].par_iter_mut().zip(batches).for_each(|(chunk, batch)| {
            chunk.input.clear();
            chunk.error = block
                .indices(batch)
                .iter()
                .try_for_each(|&i| chunk.input.push(&block.positions[i]))
                .err();
        });
        self.logits.clear();
        let rows: usize = batches.iter().map(|b| b.range.len()).sum();
        self.logits.reserve_exact(rows * MAX_MOVE_LABEL_NUM);
        Ok(())
    }

    fn last(&self, block: &Block) -> bool {
        self.start + self.used == block.batches.len()
    }

    fn infer(&mut self, block: &Block, labeler: &mut PolicyLabeler) -> bool {
        for (chunk, batch) in self.chunks[..self.used].iter_mut().zip(&block.batches[self.start..])
        {
            let model = &mut labeler.models[batch.model];
            let start = self.logits.len();
            self.logits.resize(start + batch.range.len() * MAX_MOVE_LABEL_NUM, 0.0);
            labeler.values.resize(batch.range.len(), 0.0);
            let result = match chunk.error.take() {
                Some(error) => Err(error),
                None => model.evaluate_encoded_batch(
                    chunk.input.view(),
                    &mut labeler.values,
                    &mut self.logits[start..],
                ),
            };
            if let Err(error) = result {
                // 先行バッチの順位付けで失敗した場合は、そのエラーを優先する。
                self.logits.truncate(start);
                let first = block.targets[block.indices(batch)[0]].row_number;
                self.error = Some(error.context(format!("PSV 行 {first} を先頭とするバッチ推論")));
                return false;
            }
        }
        if self.last(block) {
            for (total, count) in labeler.route_counts.iter_mut().zip(&block.counts) {
                *total += count;
            }
        }
        true
    }
}

impl Phase {
    fn finish(&mut self, start: Option<Instant>) {
        if let Some(start) = start {
            self.wait = start.elapsed().saturating_sub(self.work);
        }
    }
}

fn report(phases: [Phase; 3]) {
    let total = phases.iter().map(|p| p.work.as_secs_f64()).sum::<f64>().max(f64::EPSILON);
    let [read, run, write] = phases.map(|p| {
        format!(
            "{:.0}ms ({:.1}%)",
            p.work.as_secs_f64() * 1000.,
            p.work.as_secs_f64() * 100. / total
        )
    });
    let [r, i, w] = phases.map(|p| p.wait.as_secs_f64() * 1000.);
    eprintln!(
        "[phase timing] read={read}  run={run}  write={write}  read_wait={r:.0}ms  run_wait={i:.0}ms  write_wait={w:.0}ms"
    );
}

/// ファイルは 3 段で処理する。行数が不明な標準入力では出力が済むまで先読みしない。
pub fn stream(
    input: &mut (impl BufRead + Send),
    source: &ArchiveSource<'_>,
    count: Option<u64>,
    labeling: &mut Labeling,
    timing: bool,
    mut write: impl FnMut(
        &Position,
        &PackedSfenValue,
        i16,
        Option<(&PolicyGame, &MoveList)>,
    ) -> Result<()>,
) -> Result<u64> {
    let width = labeling.read_rows;
    let labeler = &mut labeling.labeler;
    let routes = labeler.routes.clone();
    let formats: Vec<_> = labeler.models.iter().map(|m| m.input_format().unwrap()).collect();
    let batch_size = labeler.batch_size;
    let ranking = (labeler.top_k, labeler.temperature);
    let slots = if count.is_some() { 3 } else { 1 };
    let (recycle, free) = sync_channel(slots);
    let (release, available) = sync_channel(GROUPS);
    for _ in 0..GROUPS {
        release.send(Group::default())?;
    }
    let (send, ready) = sync_channel(GROUPS);
    let (complete, results) = sync_channel(GROUPS);
    for _ in 0..slots {
        recycle.send(Block::default())?;
    }
    let mut read = Phase::default();
    let mut run = Phase::default();
    let mut output = Phase::default();
    let mut processed = 0;
    std::thread::scope(|scope| -> Result<()> {
        let reader = &mut read;
        let producer = scope.spawn(move || -> Result<()> {
            let start = timing.then(Instant::now);
            let mut offset = 0;
            'blocks: while count.is_none_or(|n| offset < n) {
                let Ok(mut block) = free.recv() else {
                    break;
                };
                let limit = count.map_or(width, |n| (n - offset).min(width as u64) as usize);
                reader.measure(timing, || {
                    block.read(input, source, source.start_row + offset, limit, count.is_none())?;
                    block.prepare(&routes, &formats, batch_size)
                })?;
                let n = block.rows.len();
                offset += n as u64;
                if n == 0 {
                    break;
                }
                let block = Arc::new(block);
                let mut start = 0;
                loop {
                    let Ok(mut group) = available.recv() else {
                        break 'blocks;
                    };
                    reader.measure(timing, || {
                        group.prepare(&block, start, &formats, batch_size.min(width))
                    })?;
                    if group.last(&block) {
                        if send.send((block, group)).is_err() {
                            break 'blocks;
                        }
                        break;
                    }
                    start += group.used;
                    if send.send((Arc::clone(&block), group)).is_err() {
                        break 'blocks;
                    }
                }
                if n < limit {
                    break;
                }
            }
            reader.finish(start);
            Ok(())
        });
        let runner = &mut run;
        scope.spawn(move || {
            let start = timing.then(Instant::now);
            for (block, mut group) in ready {
                let ok = runner.measure(timing, || group.infer(&block, labeler));
                if complete.send((block, group)).is_err() || !ok {
                    break;
                }
            }
            runner.finish(start);
        });
        let start = timing.then(Instant::now);
        let mut games = Vec::new();
        let mut ranked = Vec::with_capacity(MAX_LEGAL_MOVES);
        // 出力失敗時にも両端を join より先に閉じ、送受信待ちを解除する。
        let result = (|| -> Result<()> {
            for (block, mut group) in results {
                output.measure(timing, || -> Result<()> {
                    let (policies, _) = group.logits.as_chunks::<MAX_MOVE_LABEL_NUM>();
                    if games.len() < block.rows.len() {
                        games.resize_with(block.rows.len(), || PolicyGame::empty(ranking.0));
                    }
                    let indices =
                        block.batches[group.start..].iter().flat_map(|b| block.indices(b));
                    for (&i, logits) in indices.zip(policies) {
                        let game = &mut games[i];
                        game.fill(
                            &block.targets[i],
                            &block.legal[i],
                            block.positions[i].side_to_move(),
                            logits,
                            ranking,
                            &mut ranked,
                        )?;
                    }
                    if let Some(error) = group.error.take() {
                        return Err(error);
                    }
                    Ok(())
                })?;
                let last = group.last(&block);
                let _ = release.send(group);
                if !last {
                    continue;
                }
                // 最終組は読み手が所有権を移し、先行組はすべて順位付け済み。
                let block = Arc::into_inner(block).expect("last PSV batch group");
                output.measure(timing, || -> Result<()> {
                    for (i, row) in block.rows.iter().enumerate() {
                        let moves = &block.legal[i];
                        let policy = (!moves.is_empty()).then(|| (&games[i], moves));
                        write(&block.positions[i], row, block.targets[i].score(), policy)?;
                    }
                    processed += block.rows.len() as u64;
                    Ok(())
                })?;
                let _ = recycle.send(block);
            }
            Ok(())
        })();
        drop(release);
        drop(recycle);
        output.finish(start);
        result?;
        producer.join().expect("PSV reader")
    })?;
    if timing {
        report([read, run, output]);
    }
    Ok(processed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(rows: usize, batch_size: usize) -> Block {
        let mut position = Position::new();
        position.set_hirate();
        let mut block = Block {
            positions: vec![position],
            model_rows: vec![vec![0; rows]],
            ..Block::default()
        };
        for start in (0..rows).step_by(batch_size) {
            block.batches.push(Batch {
                model: 0,
                range: start..(start + batch_size).min(rows),
            });
        }
        block
    }

    #[test]
    fn input_and_logits_are_bounded_across_large_blocks() -> Result<()> {
        let mut groups: [Group; GROUPS] = std::array::from_fn(|_| Group::default());
        let batch_size = 2;
        let limit = GROUPS * GROUP_SIZE * batch_size;
        for rows in [limit, limit * 16 + 1] {
            let block = block(rows, batch_size);
            for (index, start) in (0..block.batches.len()).step_by(GROUP_SIZE).enumerate() {
                groups[index % GROUPS].prepare(&block, start, &[InputFormat::Basic], batch_size)?;
            }
            let inputs =
                groups.iter().flat_map(|g| &g.chunks).map(|c| c.input.capacity()).sum::<usize>();
            let logits = groups.iter().map(|g| g.logits.capacity()).sum::<usize>();
            assert_eq!(inputs, limit);
            assert_eq!(logits, limit * MAX_MOVE_LABEL_NUM);
        }
        Ok(())
    }

    #[test]
    fn alternating_formats_reuse_inactive_inputs_after_short_batches() -> Result<()> {
        let mut group = Group::default();
        let full = block(GROUP_SIZE * 2, 2);
        let short = block(1, 2);
        let basic = |group: &Group| {
            group.chunks[..group.used]
                .iter()
                .map(|c| c.input.view().basic().unwrap().0.as_ptr())
                .collect::<std::collections::BTreeSet<_>>()
        };
        group.prepare(&full, 0, &[InputFormat::Basic], 2)?;
        let original = basic(&group);
        for _ in 0..8 {
            group.prepare(&short, 0, &[InputFormat::StmTokensV1], 2)?;
            assert_eq!(group.used, 1);
            assert_eq!(group.chunks.len(), GROUP_SIZE + 1);
            group.prepare(&full, 0, &[InputFormat::Basic], 2)?;
            assert_eq!(group.used, GROUP_SIZE);
            assert_eq!(group.chunks.len(), GROUP_SIZE + 1);
            assert_eq!(basic(&group), original);
        }
        Ok(())
    }
}
