//! 独立した推論セッションと、探索スレッドから往復するバッチバッファ。

use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle, Thread};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use rshogi_core::position::Position;

use crate::features::MAX_MOVE_LABEL_NUM;
use crate::input::zeroed;
use crate::{Evaluator, InputBatchBuffer, InputFormat};

/// 一回の推論で使う事前確保済みの入出力。
pub struct InferenceBatch {
    /// encode 済みの入力。
    pub inputs: InputBatchBuffer,
    /// 入力順の期待スコア。
    pub values: Vec<f32>,
    /// 入力順に並べた policy logits。
    pub logits: Vec<f32>,
}

impl InferenceBatch {
    /// 指定形式、最大行数のバッファを確保する。
    pub fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        let policies = capacity.checked_mul(MAX_MOVE_LABEL_NUM).context("batch size overflow")?;
        Ok(Self {
            inputs: InputBatchBuffer::new(format, capacity)?,
            values: zeroed(capacity)?,
            logits: zeroed(policies)?,
        })
    }

    /// バッファの本体と配列の実容量。
    pub fn allocated_bytes(&self) -> usize {
        size_of::<Self>() - size_of::<InputBatchBuffer>()
            + self.inputs.allocated_bytes()
            + (self.logits.capacity() + self.values.capacity()) * size_of::<f32>()
    }
}

type Completion = (InferenceBatch, Result<()>);
/// 時刻付きの推論結果。
pub type TimedCompletion = (Completion, InferenceTiming);

/// 推論担当が batch を処理した時刻。
pub struct InferenceTiming {
    /// 通知付きまたは直接投入した batch の推論完了時刻。
    pub ready: Option<Instant>,
    /// batch 受信直後の時刻。
    #[cfg(feature = "inference-diagnostics")]
    pub received: Option<Instant>,
}

/// 最初の推論の投入・完了と、最後に成功した推論の時刻。
#[derive(Clone, Copy, Default)]
pub struct InferenceTimes {
    /// 最初の推論を投入した時刻。
    pub submitted: Option<Instant>,
    /// 最初の推論が成功した時刻。
    pub completed: Option<Instant>,
    /// 最後に成功した推論の完了時刻。
    pub last_completed: Option<Instant>,
    /// 推論の投入または実行で失敗があったか。
    pub failed: bool,
}

/// 診断を有効にした探索で、回収した推論結果を集約する。
#[derive(Default)]
pub struct FirstInference(Mutex<InferenceTimes>);

impl FirstInference {
    /// 回収済みの推論時刻。
    pub fn times(&self) -> InferenceTimes {
        *self.0.lock().expect("inference timing")
    }

    /// 投入時刻と、その推論が成功した場合の完了時刻を記録する。
    pub fn record(&self, submitted: Instant, ready: Option<Instant>) {
        let mut times = self.0.lock().expect("inference timing");
        if times.submitted.is_none_or(|first| submitted < first) {
            times.submitted = Some(submitted);
            times.completed = ready;
        }
        times.last_completed = times.last_completed.max(ready);
        times.failed |= ready.is_none();
    }

    /// 同期呼び出しで回収した結果とスロット内の完了時刻を対応させる。
    pub fn record_slot(&self, submitted: Instant, result: Option<&TimedCompletion>) {
        let ready = result
            .filter(|((_, result), _)| result.is_ok())
            .and_then(|(_, timing)| timing.ready);
        self.record(submitted, ready);
    }
}

struct Job {
    batch: InferenceBatch,
    notify: Option<Thread>,
    timed: bool,
}

#[derive(Default)]
struct Notify(Option<Thread>);

impl Drop for Notify {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take() {
            thread.unpark();
        }
    }
}

struct Worker {
    validates_outputs: bool,
    jobs: Option<SyncSender<Job>>,
    completed: Receiver<TimedCompletion>,
    thread: Option<JoinHandle<()>>,
    busy: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// 並列探索に貸し出す推論スロットと共有キャッシュ。
pub struct ParallelInference<'a> {
    /// 推論担当が所有するスロット。
    pub slots: &'a mut InferenceSlots,
    /// 探索ワーカーと推論担当が共有するキャッシュ。
    pub cache: crate::cache::ParallelCache<'a>,
}

/// スロットごとに一つのセッションを所有する常駐推論スレッド。
pub struct InferenceSlots {
    workers: Vec<Worker>,
    format: InputFormat,
    capacity: usize,
    scalar: Option<InferenceBatch>,
}

impl InferenceSlots {
    /// 各ワーカー上でセッションを直列に作成する。factory は必要な warmup まで行う。
    pub fn new<E: Evaluator>(
        count: usize,
        factory: impl Fn() -> Result<E> + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!((2..=8).contains(&count), "inference slot count must be 2..=8");
        let factory = Arc::new(factory);
        let mut workers = Vec::with_capacity(count);
        let mut layout = None;
        for slot in 0..count {
            let (submit, jobs) = sync_channel::<Job>(1);
            let (finish, completed) = sync_channel(1);
            let (ready, initialized) = sync_channel(0);
            let factory = factory.clone();
            let thread =
                thread::Builder::new().name(format!("dl-inference-{slot}")).spawn(move || {
                    let prepared = factory().and_then(|evaluator| {
                        let layout = evaluator
                            .input_format()
                            .zip(evaluator.encoded_batch_capacity())
                            .filter(|&(_, capacity)| capacity > 1)
                            .context("InferenceSlots requires an encoded batch evaluator")?;
                        Ok((evaluator, layout))
                    });
                    let mut evaluator = match prepared {
                        Ok((evaluator, layout)) => {
                            let settings = (layout, evaluator.validates_batch_outputs());
                            if ready.send(Ok(settings)).is_err() {
                                return;
                            }
                            evaluator
                        }
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return;
                        }
                    };
                    // パニック時にも完了チャネルが閉じてから探索担当を起こす。
                    let mut notify = Notify::default();
                    let completed = finish;
                    while let Ok(Job {
                        mut batch,
                        notify: thread,
                        timed,
                    }) = jobs.recv()
                    {
                        notify.0 = thread;
                        #[cfg(feature = "inference-diagnostics")]
                        let received = Some(Instant::now());
                        let count = batch.inputs.len();
                        let result = evaluator.evaluate_encoded_batch(
                            batch.inputs.view(),
                            &mut batch.values[..count],
                            &mut batch.logits[..count * MAX_MOVE_LABEL_NUM],
                        );
                        let timing = InferenceTiming {
                            ready: timed.then(Instant::now),
                            #[cfg(feature = "inference-diagnostics")]
                            received,
                        };
                        if completed.send(((batch, result), timing)).is_err() {
                            break;
                        }
                        drop(Notify(notify.0.take()));
                    }
                })?;
            let mut worker = Worker {
                validates_outputs: false,
                jobs: Some(submit),
                completed,
                thread: Some(thread),
                busy: false,
            };
            let (current, validates_outputs) =
                initialized.recv().context("inference worker failed to initialize")??;
            worker.validates_outputs = validates_outputs;
            workers.push(worker);
            ensure!(
                layout.is_none_or(|layout| layout == current),
                "inference slot layout mismatch"
            );
            layout = Some(current);
        }
        let (format, capacity) = layout.context("no inference slots")?;
        Ok(Self {
            workers,
            format,
            capacity,
            scalar: Some(InferenceBatch::new(format, 1)?),
        })
    }

    /// 指定スロットが batch の全出力を検証するか。
    pub fn validates_batch_outputs(&self, slot: usize) -> bool {
        self.workers.get(slot).is_some_and(|worker| worker.validates_outputs)
    }

    /// スロット数、入力形式、各セッションの最大行数。
    pub fn layout(&self) -> (usize, InputFormat, usize) {
        (self.workers.len(), self.format, self.capacity)
    }

    /// いずれかのワーカーとの通信が切断されたか。
    pub fn is_disconnected(&self) -> bool {
        self.workers.iter().any(|worker| worker.jobs.is_none())
    }

    /// 空いているスロットへバッファの所有権を渡す。
    pub fn submit(&mut self, slot: usize, batch: InferenceBatch) -> Result<()> {
        self.submit_waiting::<false>(slot, batch)
    }

    /// 完了または推論スレッド切断後に探索担当を起こす。
    pub fn submit_notifying(
        &mut self,
        slot: usize,
        batch: InferenceBatch,
        notify: Thread,
    ) -> Result<()> {
        self.submit_job(
            slot,
            Job {
                batch,
                notify: Some(notify),
                timed: true,
            },
        )
    }

    /// 探索診断用に、通知なしで完了時刻付きの推論を投入する。
    pub fn submit_timed(&mut self, slot: usize, batch: InferenceBatch) -> Result<()> {
        self.submit_waiting::<true>(slot, batch)
    }

    fn submit_waiting<const TIMED: bool>(
        &mut self,
        slot: usize,
        batch: InferenceBatch,
    ) -> Result<()> {
        self.submit_job(
            slot,
            Job {
                batch,
                notify: None,
                timed: TIMED,
            },
        )
    }

    fn submit_job(&mut self, slot: usize, job: Job) -> Result<()> {
        validate_batch(&job.batch, self.format, self.capacity)?;
        self.workers.get_mut(slot).context("invalid inference slot")?.submit(job)
    }

    /// 探索ワーカーが直接使うため、各スロットを排他的に貸し出す。
    pub fn borrow_slots(&mut self) -> impl Iterator<Item = InferenceSlot<'_>> {
        self.workers.iter_mut().map(|worker| InferenceSlot {
            worker,
            format: self.format,
            capacity: self.capacity,
        })
    }

    /// 結果が到着したスロットだけを回収する。
    pub fn try_receive(&mut self, slot: usize) -> Result<Option<(InferenceBatch, Result<()>)>> {
        Ok(self.try_receive_timed(slot)?.map(|(completion, _)| completion))
    }

    /// 到着済みの結果と、通知付き投入時の推論完了時刻を回収する。
    fn try_receive_timed(&mut self, slot: usize) -> Result<Option<(Completion, Option<Instant>)>> {
        Ok(self
            .try_receive_with_timing(slot)?
            .map(|(result, timing)| (result, timing.ready)))
    }

    /// 到着済みの結果と推論の時刻を回収する。
    pub fn try_receive_with_timing(&mut self, slot: usize) -> Result<Option<TimedCompletion>> {
        let worker = self.workers.get_mut(slot).context("invalid inference slot")?;
        ensure!(worker.busy, "inference slot has no pending batch");
        match worker.completed.try_recv() {
            Ok(result) => {
                worker.busy = false;
                Ok(Some(result))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                worker.busy = false;
                worker.jobs = None;
                anyhow::bail!("inference worker disconnected")
            }
        }
    }

    /// 指定スロットの結果を待ち、推論が失敗した場合もバッファを返す。
    pub fn receive(&mut self, slot: usize) -> Result<(InferenceBatch, Result<()>)> {
        self.receive_with_timing(slot).map(|(completion, _)| completion)
    }

    /// 指定スロットの結果と推論時刻を回収する。
    pub fn receive_with_timing(&mut self, slot: usize) -> Result<TimedCompletion> {
        self.workers.get_mut(slot).context("invalid inference slot")?.receive()
    }
}

/// 常駐推論スレッドを探索ワーカーから直接使うための排他的な借用。
pub struct InferenceSlot<'a> {
    worker: &'a mut Worker,
    format: InputFormat,
    capacity: usize,
}

impl InferenceSlot<'_> {
    /// 借用したスロットが batch の全出力を検証するか。
    pub fn validates_batch_outputs(&self) -> bool {
        self.worker.validates_outputs
    }

    /// 推論担当に batch を渡し、結果を受信するまで待つ。
    pub fn evaluate(&mut self, batch: InferenceBatch) -> Result<TimedCompletion> {
        validate_batch(&batch, self.format, self.capacity)?;
        self.worker.submit(Job {
            batch,
            notify: None,
            timed: true,
        })?;
        self.worker.receive()
    }
}

fn validate_batch(batch: &InferenceBatch, format: InputFormat, capacity: usize) -> Result<()> {
    let inputs = batch.inputs.view();
    ensure!(
        !inputs.is_empty()
            && inputs.format() == format
            && inputs.len() <= capacity
            && batch.values.len() >= inputs.len()
            && batch.logits.len() / MAX_MOVE_LABEL_NUM >= inputs.len(),
        "invalid inference batch"
    );
    Ok(())
}

impl Worker {
    fn submit(&mut self, job: Job) -> Result<()> {
        ensure!(!self.busy, "inference slot is busy");
        let result = self.jobs.as_ref().context("inference worker is closed")?.send(job);
        if result.is_err() {
            self.jobs = None;
            anyhow::bail!("inference worker disconnected");
        }
        self.busy = true;
        Ok(())
    }

    fn receive(&mut self) -> Result<TimedCompletion> {
        ensure!(self.busy, "inference slot has no pending batch");
        self.busy = false;
        let result = self.completed.recv().context("inference worker disconnected");
        if result.is_err() {
            self.jobs = None;
        }
        result
    }
}

impl Evaluator for InferenceSlots {
    fn input_format(&self) -> Option<InputFormat> {
        Some(self.format)
    }

    fn inference_slots(&mut self) -> Option<&mut InferenceSlots> {
        Some(self)
    }

    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32> {
        self.evaluate_scalar::<false>(position, logits, None)
    }

    fn evaluate_traced(
        &mut self,
        position: &Position,
        logits: &mut [f32],
        trace: &FirstInference,
    ) -> Result<f32> {
        self.evaluate_scalar::<true>(position, logits, Some(trace))
    }
}

impl InferenceSlots {
    fn evaluate_scalar<const TRACE: bool>(
        &mut self,
        position: &Position,
        logits: &mut [f32],
        trace: Option<&FirstInference>,
    ) -> Result<f32> {
        ensure!(logits.len() == MAX_MOVE_LABEL_NUM, "incorrect policy buffer length");
        ensure!(!self.workers[0].busy, "inference slot is busy");
        let mut batch = self.scalar.take().context("inference worker is unavailable")?;
        batch.inputs.clear();
        if let Err(error) = batch.inputs.push(position) {
            self.scalar = Some(batch);
            return Err(error);
        }
        let (batch, result) = if TRACE {
            let submitted = Instant::now();
            let result = self.submit_timed(0, batch).and_then(|()| self.receive_with_timing(0));
            trace.expect("inference timing").record_slot(submitted, result.as_ref().ok());
            result?.0
        } else {
            self.submit(0, batch)?;
            self.receive(0)?
        };
        let value = batch.values[0];
        if result.is_ok() {
            logits.copy_from_slice(&batch.logits);
        }
        self.scalar = Some(batch);
        result.map(|()| value)
    }
}
