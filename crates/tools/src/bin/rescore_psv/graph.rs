use super::{HostBuf, OnnxInputElement, OnnxPipelineConfig, Position, Result};
use rshogi_dl::InputFormat;
use rshogi_dl::onnx::{FixedBatchRunner, FixedBatchSignature, ModelOptions, OnnxConfig};
use std::sync::mpsc;
use std::thread;

pub(super) fn settings(config: &OnnxPipelineConfig<'_>, gpu_id: i32) -> OnnxConfig {
    OnnxConfig {
        model_path: config.onnx_path.to_owned(),
        gpu_id,
        use_tensorrt: true,
        tensorrt_cache: config.tensorrt_cache.map(ToOwned::to_owned),
        batch_size: config.batch_size,
        tensorrt_batch_profiles: Vec::new(),
        tensorrt: Default::default(),
        intra_threads: 1,
        gpu_provider: Default::default(),
    }
}

pub(super) fn start_sessions<T>(
    config: &OnnxPipelineConfig<'_>,
    gpus: &[i32],
    signature: Option<FixedBatchSignature>,
    build: impl Fn(OnnxConfig, FixedBatchSignature, bool) -> Result<Worker<T>>,
) -> Result<Vec<Worker<T>>> {
    let Some(signature) = signature else {
        return Ok(Vec::new());
    };
    let mut workers = Vec::with_capacity(gpus.len());
    // 捕捉中は別セッションの CUDA 呼び出しも重ねない。build は捕捉が終わるまで待つ。
    for &gpu in gpus {
        workers.push(build(settings(config, gpu), signature, config.expand.is_some())?);
    }
    Ok(workers)
}

#[derive(Default)]
pub(super) struct Outputs {
    pub values: Vec<f32>,
    pub policy: Vec<f32>,
}

impl Outputs {
    fn receive(&mut self, values: &[f32], policy: Option<&[f32]>) {
        self.values.clear();
        self.values.extend_from_slice(values);
        self.policy.clear();
        if let Some(logits) = policy {
            self.policy.extend_from_slice(logits);
        }
    }
}

struct Batch<T> {
    first: Vec<T>,
    second: Vec<T>,
    rows: usize,
    outputs: Outputs,
}

// ファイルごとの処理スレッドが終了しても、捕捉したスレッド上にセッションを保持する。
pub(super) struct Worker<T> {
    requests: Option<mpsc::SyncSender<Batch<T>>>,
    replies: mpsc::Receiver<Result<Batch<T>>>,
    thread: Option<thread::JoinHandle<()>>,
    outputs: Outputs,
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl<T: OnnxInputElement> Worker<T> {
    fn start<F>(
        rows: usize,
        policy: bool,
        build: impl FnOnce() -> Result<F> + Send + 'static,
    ) -> Result<Self>
    where
        F: FnMut(&mut Batch<T>) -> Result<()>,
    {
        let (ready_tx, ready) = mpsc::channel();
        let (requests, rx) = mpsc::sync_channel::<Batch<T>>(1);
        let (tx, replies) = mpsc::sync_channel(1);
        let handle = thread::Builder::new().spawn(move || {
            let mut run = match build() {
                Ok(run) => run,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            if ready_tx.send(Ok(())).is_err() {
                return;
            }
            for mut batch in rx {
                let result = run(&mut batch).map(|()| batch);
                if tx.send(result).is_err() {
                    break;
                }
            }
        })?;
        let worker = Self {
            requests: Some(requests),
            replies,
            thread: Some(handle),
            outputs: Outputs {
                values: Vec::with_capacity(rows),
                policy: Vec::with_capacity(if policy {
                    rows * rshogi_dl::features::MAX_MOVE_LABEL_NUM
                } else {
                    0
                }),
            },
        };
        ready.recv()??;
        Ok(worker)
    }

    pub(super) fn run(
        &mut self,
        first: &mut HostBuf<T>,
        second: &mut HostBuf<T>,
        rows: usize,
    ) -> Result<&Outputs> {
        let (HostBuf::Paged(a), HostBuf::Paged(b)) = (first, second) else {
            anyhow::bail!("fixed batch requires owned host buffers");
        };
        self.requests
            .as_ref()
            .expect("live worker")
            .send(Batch {
                first: std::mem::take(a),
                second: std::mem::take(b),
                rows,
                outputs: std::mem::take(&mut self.outputs),
            })
            .map_err(|_| anyhow::anyhow!("CUDA Graph worker stopped"))?;
        let batch = self.replies.recv()??;
        *a = batch.first;
        *b = batch.second;
        self.outputs = batch.outputs;
        Ok(&self.outputs)
    }
}

pub(super) fn pad<T: Copy>(data: &mut [T], width: usize, rows: usize) {
    if width == 0 || rows == 0 {
        return;
    }
    let (real, tail) = data.split_at_mut(rows * width);
    for row in tail.chunks_exact_mut(width) {
        row.copy_from_slice(&real[..width]);
    }
}

fn initial_position() -> Position {
    let mut pos = Position::new();
    pos.set_hirate();
    pos
}

pub(super) fn planes(
    cfg: OnnxConfig,
    signature: FixedBatchSignature,
    policy: bool,
) -> Result<Worker<f32>> {
    use rshogi_dl::features::{FEATURES1_SIZE, FEATURES2_SIZE, make_input_features};
    Worker::start(cfg.batch_size, policy, move || {
        let mut runner = signature.plane_runner(&cfg, &ModelOptions::default(), policy, None)?;
        let mut first = vec![0.; cfg.batch_size * FEATURES1_SIZE];
        let mut second = vec![0.; cfg.batch_size * FEATURES2_SIZE];
        make_input_features(
            &initial_position(),
            &mut first[..FEATURES1_SIZE],
            &mut second[..FEATURES2_SIZE],
        );
        pad(&mut first, FEATURES1_SIZE, 1);
        pad(&mut second, FEATURES2_SIZE, 1);
        for _ in 0..4 {
            runner.run([&first, &second], cfg.batch_size, |_, _| ())?;
        }
        Ok(move |batch: &mut Batch<f32>| {
            runner
                .run([&batch.first, &batch.second], batch.rows, |v, p| batch.outputs.receive(v, p))
        })
    })
}

pub(super) fn tokens<T>(
    cfg: OnnxConfig,
    format: InputFormat,
    policy: bool,
    encode: impl FnOnce(&Position, &mut [T]) -> Result<()> + Send + 'static,
) -> Result<Worker<T>>
where
    T: OnnxInputElement + ort::value::PrimitiveTensorElementType + std::fmt::Debug,
{
    Worker::start(cfg.batch_size, policy, move || {
        let mut runner =
            FixedBatchRunner::<T, 1>::new(&cfg, &ModelOptions::default(), format, policy, None)?;
        let width = format.token_row_len().expect("token format");
        let mut tokens = vec![T::ZERO; cfg.batch_size * width];
        encode(&initial_position(), &mut tokens[..width])?;
        pad(&mut tokens, width, 1);
        for _ in 0..4 {
            runner.run([&tokens], cfg.batch_size, |_, _| ())?;
        }
        Ok(move |batch: &mut Batch<T>| {
            runner.run([&batch.first], batch.rows, |v, p| batch.outputs.receive(v, p))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_batch_preserves_real_rows_and_replaces_stale_padding() {
        let mut data = [1, 2, 3, 4, 5, 6, 7, 8];
        pad(&mut data, 2, 2);
        assert_eq!(data, [1, 2, 3, 4, 1, 2, 1, 2]);
    }
}
