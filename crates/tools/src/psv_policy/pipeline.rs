//! PSV の読み取り、モデル別の推論、入力順の出力を並行して行う。

use std::io::BufRead;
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

struct Chunk {
    model: usize,
    range: std::ops::Range<usize>,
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
    chunks: Vec<Chunk>,
    logits: Vec<f32>,
    order: Vec<usize>,
    error: Option<anyhow::Error>,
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
        self.order.clear();
        self.order.resize(n, 0);
        let mut offset = 0;
        let mut used = 0;
        for (model, (rows, &format)) in self.model_rows.iter().zip(formats).enumerate() {
            for (part, batch) in rows.chunks(batch_size).enumerate() {
                let start = part * batch_size;
                let range = start..start + batch.len();
                if let Some(chunk) = self.chunks.get_mut(used) {
                    if chunk.input.view().format() != format || chunk.input.capacity() < batch.len()
                    {
                        chunk.input = InputBatchBuffer::new(format, batch.len())?;
                    }
                    chunk.model = model;
                    chunk.range = range;
                } else {
                    self.chunks.push(Chunk {
                        model,
                        range,
                        input: InputBatchBuffer::new(format, batch.len())?,
                        error: None,
                    });
                }
                for &i in batch {
                    self.order[i] = offset;
                    offset += 1;
                }
                used += 1;
            }
        }
        self.chunks.truncate(used);
        self.chunks.par_iter_mut().for_each(|chunk| {
            let rows = &self.model_rows[chunk.model][chunk.range.clone()];
            chunk.input.clear();
            chunk.error = rows.iter().try_for_each(|&i| chunk.input.push(&self.positions[i])).err();
        });
        Ok(())
    }

    fn infer(&mut self, labeler: &mut PolicyLabeler) -> bool {
        self.logits.clear();
        for chunk in &mut self.chunks {
            let model = &mut labeler.models[chunk.model];
            let batch = &self.model_rows[chunk.model][chunk.range.clone()];
            let start = self.logits.len();
            self.logits.resize(start + batch.len() * MAX_MOVE_LABEL_NUM, 0.0);
            labeler.values.resize(batch.len(), 0.0);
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
                let first = self.targets[batch[0]].row_number;
                self.error = Some(error.context(format!("PSV 行 {first} を先頭とするバッチ推論")));
                return false;
            }
        }
        for (total, count) in labeler.route_counts.iter_mut().zip(&self.counts) {
            *total += count;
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
    let (send, ready) = sync_channel(0);
    let (complete, results) = sync_channel(0);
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
            while count.is_none_or(|n| offset < n) {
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
                if n == 0 || send.send(block).is_err() || n < limit {
                    break;
                }
            }
            reader.finish(start);
            Ok(())
        });
        let runner = &mut run;
        scope.spawn(move || {
            let start = timing.then(Instant::now);
            for mut block in ready {
                let ok = runner.measure(timing, || block.infer(labeler));
                if complete.send(block).is_err() || !ok {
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
            for mut block in results {
                output.measure(timing, || -> Result<()> {
                    let (policies, _) = block.logits.as_chunks::<MAX_MOVE_LABEL_NUM>();
                    if games.len() < policies.len() {
                        games.resize_with(policies.len(), || PolicyGame::empty(ranking.0));
                    }
                    for ((&i, logits), game) in
                        block.model_rows.iter().flatten().zip(policies).zip(&mut games)
                    {
                        game.fill(
                            &block.targets[i],
                            &block.legal[i],
                            block.positions[i].side_to_move(),
                            logits,
                            ranking,
                            &mut ranked,
                        )?;
                    }
                    if let Some(error) = block.error.take() {
                        return Err(error);
                    }
                    for (i, row) in block.rows.iter().enumerate() {
                        let moves = &block.legal[i];
                        let policy = (!moves.is_empty()).then(|| (&games[block.order[i]], moves));
                        write(&block.positions[i], row, block.targets[i].score(), policy)?;
                    }
                    processed += block.rows.len() as u64;
                    Ok(())
                })?;
                let _ = recycle.send(block);
            }
            Ok(())
        })();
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
