use super::*;
use ort::memory::Allocator;
use ort::session::IoBinding;
use ort::value::{Shape, Tensor, TensorValueType};

pub(super) fn output_shapes(policy: bool) -> Vec<(&'static str, Vec<i64>)> {
    let mut outputs = Vec::with_capacity(2);
    if policy {
        outputs.push(("output_policy", vec![MAX_MOVE_LABEL_NUM as i64]));
    }
    outputs.push(("output_value", vec![1]));
    outputs
}

fn fixed_cache(root: &Path, rows: usize, level: Option<u8>) -> PathBuf {
    let path = root.join(format!("fixed-rows{rows}"));
    match level {
        Some(level) => path.join(format!("optimization-level{level}")),
        None => path.join("provider-level"),
    }
}

fn validate_settings(cfg: &OnnxConfig, options: &ModelOptions, level: Option<u8>) -> Result<()> {
    options.validate_execution(cfg, true)?;
    anyhow::ensure!(
        level.is_none_or(|level| level <= 5),
        "TensorRT builder optimization level must be 0..=5"
    );
    anyhow::ensure!(
        cfg.batch_size <= isize::MAX as usize / (FEATURES1_SIZE * size_of::<f32>()),
        "buffer size overflow"
    );
    Ok(())
}

fn has_policy_output(session: &Session) -> bool {
    session.outputs().iter().any(|o| o.name() == "output_policy")
}

fn needs_policy(requested: bool, present: bool) -> bool {
    requested || present
}

fn check_runner_input(
    expected: (InputFormat, BasicInputType),
    actual: (InputFormat, BasicInputType),
) -> Result<()> {
    anyhow::ensure!(
        expected.0 == actual.0,
        "FixedBatchRunner input format {:?} does not match model {:?}",
        expected.0,
        actual.0
    );
    anyhow::ensure!(
        expected.1 == actual.1,
        "FixedBatchRunner type argument {} does not match model input {}",
        expected.1.label(),
        actual.1.label()
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum FixedModel<'a> {
    Explicit { policy: bool },
    Probed { cache_dir: Option<&'a Path> },
}

struct GraphInput<T: PrimitiveTensorElementType + std::fmt::Debug> {
    device: Tensor<T>,
    staged: Tensor<T>,
}

/// 固定幅の TensorRT セッションと CUDA Graph の入出力を所有する。幅ごとに独立して構築する。
/// 実行を担当するスレッドで CUDA Graph の捕捉を済ませ、その後は別のスレッドに移さずに使うことを推奨する。
pub struct FixedBatchRunner<T: PrimitiveTensorElementType + std::fmt::Debug, const N: usize> {
    binding: IoBinding,
    inputs: [GraphInput<T>; N],
    policy: Option<Vec<f32>>,
    value: Vec<f32>,
    // GPU テンソルと binding を先に解放し、確保元の allocator と session を最後まで保持する。
    _gpu_allocator: Allocator,
    _pinned_allocator: Allocator,
    session: Session,
    copies: CudaCopies,
    gpu_id: i32,
    rows: usize,
}

type SetCudaDevice = unsafe extern "C" fn(i32) -> i32;
type CudaMemcpy =
    unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_void, usize, i32) -> i32;

const CUDA_HOST_TO_DEVICE: i32 = 1;
const CUDA_DEVICE_TO_HOST: i32 = 2;

struct CudaCopies {
    set_device: SetCudaDevice,
    memcpy: CudaMemcpy,
    _library: libloading::Library,
}

impl CudaCopies {
    fn new() -> Result<Self> {
        // SAFETY: 固定名の CUDA 12 Runtime から ABI が既知の関数を取得し、呼び出し中ライブラリを保持する。
        let (library, set_device, memcpy) = unsafe {
            let library = libloading::Library::new(CUDA_RUNTIME_LIBRARY).map_err(|error| {
                anyhow::anyhow!("TensorRTGraph requires {CUDA_RUNTIME_LIBRARY}: {error}")
            })?;
            let set_device = *library.get(b"cudaSetDevice\0")?;
            let memcpy = *library.get(b"cudaMemcpy\0")?;
            (library, set_device, memcpy)
        };
        Ok(Self {
            set_device,
            memcpy,
            _library: library,
        })
    }

    fn activate(&self, device: i32) -> Result<()> {
        // SAFETY: 整数のデバイス番号のみを渡し、CUDA Runtime のエラーを確認する。
        let code = unsafe { (self.set_device)(device) };
        anyhow::ensure!(code == 0, "cudaSetDevice error {code}");
        Ok(())
    }

    fn upload<T: PrimitiveTensorElementType + std::fmt::Debug>(
        &self,
        source: &Tensor<T>,
        target: &mut Tensor<T>,
    ) -> Result<()> {
        anyhow::ensure!(
            source.shape() == target.shape()
                && source.memory_info().allocation_device() == AllocationDevice::CUDA_PINNED
                && target.memory_info().allocation_device() == AllocationDevice::CUDA,
            "unexpected CUDA upload buffers"
        );
        // SAFETY: 同じ形状の独立したテンソル間で、pinned hostからdeviceへの同期コピーを行う。
        let code = unsafe {
            (self.memcpy)(
                target.data_ptr_mut(),
                source.data_ptr(),
                source.shape().num_elements() * size_of::<T>(),
                CUDA_HOST_TO_DEVICE,
            )
        };
        anyhow::ensure!(code == 0, "cudaMemcpy upload error {code}");
        Ok(())
    }

    fn download(&self, source: &Tensor<f32>, target: &mut [f32]) -> Result<()> {
        anyhow::ensure!(
            target.len() <= source.shape().num_elements()
                && source.memory_info().allocation_device() == AllocationDevice::CUDA,
            "unexpected CUDA download buffers"
        );
        // SAFETY: 完了済みの device 出力の範囲内から、独立した host スライスの長さだけ同期コピーする。
        let code = unsafe {
            (self.memcpy)(
                target.as_mut_ptr().cast(),
                source.data_ptr(),
                size_of_val(target),
                CUDA_DEVICE_TO_HOST,
            )
        };
        anyhow::ensure!(code == 0, "cudaMemcpy download error {code}");
        Ok(())
    }
}

impl<T: PrimitiveTensorElementType + std::fmt::Debug + Copy + 'static, const N: usize>
    FixedBatchRunner<T, N>
{
    /// basic の f32 または u8 の 2 入力、あるいは i64 または u8 の token 1 入力を受け付ける。
    /// policy が false なら値だけのモデルも受理し、方策をホストへ転送しない。
    /// level は 0〜5。None なら TensorRT に任せる。
    ///
    /// 各ワーカーで次の初期化を一つずつ行い、全員の捕捉が終わってから並列実行する。
    /// ```no_run
    /// use rshogi_dl::{InputFormat, onnx::{FixedBatchRunner, ModelOptions, OnnxConfig}};
    /// fn prepare(cfg: &OnnxConfig, planes: [&[f32]; 2]) -> anyhow::Result<FixedBatchRunner<f32, 2>> {
    ///     let mut runner = FixedBatchRunner::new(cfg, &ModelOptions::default(), InputFormat::Basic, true, None)?;
    ///     for _ in 0..4 {
    ///         runner.run(planes, cfg.batch_size, |_, _| ())?;
    ///     }
    ///     Ok(runner)
    /// }
    /// ```
    pub fn new(
        cfg: &OnnxConfig,
        options: &ModelOptions,
        format: InputFormat,
        policy: bool,
        level: Option<u8>,
    ) -> Result<Self> {
        let kind = if format == InputFormat::Basic
            && T::into_tensor_element_type() == TensorElementType::Uint8
        {
            BasicInputType::Byte
        } else {
            BasicInputType::Float
        };
        Self::build(
            cfg,
            options,
            (format, kind),
            FixedModel::Explicit { policy },
            TensorRtBuild {
                cuda_graph: true,
                level,
            },
        )
    }

    pub(super) fn for_model(
        cfg: &OnnxConfig,
        options: &ModelOptions,
        signature: (InputFormat, BasicInputType),
        cache_dir: Option<&Path>,
    ) -> Result<Self> {
        let build = TensorRtBuild {
            cuda_graph: true,
            ..TensorRtBuild::for_format(signature.0)
        };
        Self::build(cfg, options, signature, FixedModel::Probed { cache_dir }, build)
    }

    fn layout(
        (format, kind): (InputFormat, BasicInputType),
        rows: usize,
    ) -> Result<([&'static str; N], [Shape; N])> {
        let ty = T::into_tensor_element_type();
        let (names, shapes) = if let Some(width) = format.token_row_len() {
            let expected = if format == InputFormat::StmTokensV1 {
                TensorElementType::Int64
            } else {
                TensorElementType::Uint8
            };
            anyhow::ensure!(
                N == 1 && ty == expected,
                "fixed token input requires <{expected}, 1>, got <{ty}, {N}>"
            );
            (["tokens"; N], std::array::from_fn(|_| Shape::from([rows, width])))
        } else {
            anyhow::ensure!(
                N == 2 && ty == kind.element_type(),
                "fixed plane input requires <f32, 2> or <u8, 2>, got <{ty}, {N}>"
            );
            let names = kind.names();
            let shapes = kind.shapes(rows);
            (std::array::from_fn(|i| names[i]), std::array::from_fn(|i| shapes[i].clone()))
        };
        Ok((names, shapes))
    }

    fn build(
        cfg: &OnnxConfig,
        options: &ModelOptions,
        signature: (InputFormat, BasicInputType),
        model: FixedModel<'_>,
        build: TensorRtBuild,
    ) -> Result<Self> {
        validate_settings(cfg, options, build.level)?;
        let rows = cfg.batch_size;
        let (names, shapes) = Self::layout(signature, rows)?;
        let copies = CudaCopies::new()?;
        copies.activate(cfg.gpu_id)?;
        let signature = (with_position_rules(signature.0, Default::default()), signature.1);
        let load = build_session(cfg, options, signature, rows..=rows, build, |cfg, format| {
            let root = match model {
                FixedModel::Explicit { .. } => {
                    tensorrt_engine_cache_dir(cfg, format, options.tensorrt_workspace_bytes)?
                }
                FixedModel::Probed { cache_dir } => cache_dir.map(Path::to_owned),
            };
            Ok(root.map(|root| fixed_cache(&root, rows, build.level)))
        });
        let policy = match model {
            FixedModel::Explicit { policy } => policy,
            FixedModel::Probed { .. } => true,
        };
        // 入力名が違うと TensorRT のプロファイル作成で失敗し、実際の型を取得できない。
        let session = load
            .map_err(|error| {
                if matches!(model, FixedModel::Explicit { .. })
                    && let Ok(Ok(probe)) = input_probe_session(cfg)
                    && let Err(mismatch) =
                        input_signature(&probe, needs_policy(policy, has_policy_output(&probe)))
                            .and_then(|actual| check_runner_input(signature, actual))
                {
                    return error.context(mismatch);
                }
                error
            })?
            .inner;
        let has_policy = has_policy_output(&session);
        let require_policy = needs_policy(policy, has_policy);
        let actual = input_signature(&session, require_policy)?;
        match model {
            FixedModel::Explicit { .. } => check_runner_input(signature, actual)?,
            FixedModel::Probed { .. } => check_session_input(cfg, signature, actual)?,
        }
        validate_model_outputs(&session, rows, signature.0, require_policy)?;
        let memory = MemoryInfo::new(
            AllocationDevice::CUDA,
            cfg.gpu_id,
            AllocatorType::Device,
            MemoryType::Default,
        )
        .map_err(ort_err)?;
        let gpu = Allocator::new(&session, memory).map_err(ort_err)?;
        let pinned = Allocator::new(
            &session,
            MemoryInfo::new(
                AllocationDevice::CUDA_PINNED,
                cfg.gpu_id,
                AllocatorType::Device,
                MemoryType::CPUInput,
            )
            .map_err(ort_err)?,
        )
        .map_err(ort_err)?;
        let mut binding = session.create_binding().map_err(ort_err)?;
        let mut inputs = [const { None }; N];
        for ((slot, name), shape) in inputs.iter_mut().zip(names).zip(shapes) {
            let device = Tensor::new(&gpu, shape.clone()).map_err(ort_err)?;
            let staged = Tensor::new(&pinned, shape).map_err(ort_err)?;
            binding.bind_input(name, &device).map_err(ort_err)?;
            *slot = Some(GraphInput { device, staged });
        }
        if has_policy {
            binding
                .bind_output(
                    "output_policy",
                    Tensor::<f32>::new(&gpu, [rows, MAX_MOVE_LABEL_NUM]).map_err(ort_err)?,
                )
                .map_err(ort_err)?;
        }
        binding
            .bind_output("output_value", Tensor::<f32>::new(&gpu, [rows, 1]).map_err(ort_err)?)
            .map_err(ort_err)?;
        Ok(Self {
            binding,
            inputs: inputs.map(|input| input.expect("all graph inputs initialized")),
            policy: policy.then(|| zeroed_rows(rows, MAX_MOVE_LABEL_NUM)).transpose()?,
            value: zeroed(rows)?,
            _gpu_allocator: gpu,
            _pinned_allocator: pinned,
            session,
            copies,
            gpu_id: cfg.gpu_id,
            rows,
        })
    }

    /// 実行時の固定行数。
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// 固定幅まで補った入力を渡し、先頭 rows 行の検証済み出力を借りる。
    /// 初回の通常実行と capture は他のセッションと重ねずに行う。
    pub fn run<R>(
        &mut self,
        inputs: [&[T]; N],
        rows: usize,
        consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
    ) -> Result<R> {
        #[cfg(feature = "inference-diagnostics")]
        let mut timings = crate::InferenceTimings::default();
        self.forward(
            inputs,
            rows,
            self.policy.is_some(),
            consume,
            #[cfg(feature = "inference-diagnostics")]
            &mut ForwardTimer::new(&mut timings, rows),
        )
    }

    pub(super) fn forward<R>(
        &mut self,
        inputs: [&[T]; N],
        rows: usize,
        need_policy: bool,
        consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
        #[cfg(feature = "inference-diagnostics")] timer: &mut ForwardTimer<'_>,
    ) -> Result<R> {
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::InputBind);
        inference_ensure!(
            timer,
            (1..=self.rows).contains(&rows),
            "incorrect fixed batch row count"
        );
        inference_ensure!(
            timer,
            !need_policy || self.policy.is_some(),
            "policy output unavailable"
        );
        inference_try!(timer, self.copies.activate(self.gpu_id));
        for (input, buffer) in inputs.into_iter().zip(&mut self.inputs) {
            let (_, staged) =
                inference_try!(timer, buffer.staged.try_extract_tensor_mut().map_err(ort_err));
            inference_ensure!(
                timer,
                staged.len() == input.len(),
                "incorrect fixed batch input length"
            );
            staged.copy_from_slice(input);
            inference_try!(timer, self.copies.upload(&buffer.staged, &mut buffer.device));
        }
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::RunBinding);
        let outputs =
            inference_try!(timer, self.session.run_binding(&self.binding).map_err(ort_err));
        inference_try!(timer, self.binding.synchronize_outputs().map_err(ort_err));
        #[cfg(feature = "inference-diagnostics")]
        timer.advance(InferenceStage::OutputValidationCopy);
        let result = inference_try!(
            timer,
            receive_outputs(
                &mut self.value,
                self.policy.as_deref_mut().filter(|_| need_policy),
                rows,
                |name, target| {
                    let source =
                        outputs[name].downcast_ref::<TensorValueType<f32>>().map_err(ort_err)?;
                    self.copies.download(&source, target)
                },
                consume,
            )
        );
        #[cfg(feature = "inference-diagnostics")]
        timer.finish();
        Ok(result)
    }
}

fn receive_outputs<R>(
    values: &mut [f32],
    policy: Option<&mut [f32]>,
    rows: usize,
    mut download: impl FnMut(&str, &mut [f32]) -> Result<()>,
    consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
) -> Result<R> {
    let values = &mut values[..rows];
    download("output_value", values)?;
    anyhow::ensure!(
        values.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)),
        "invalid expected score"
    );
    let policy = if let Some(policy) = policy {
        let logits = &mut policy[..rows * MAX_MOVE_LABEL_NUM];
        download("output_policy", logits)?;
        anyhow::ensure!(policy_logits_are_finite(logits), "non-finite policy logits");
        Some(&*logits)
    } else {
        None
    };
    Ok(consume(values, policy))
}

/// 固定幅のセッションを作る前に読み取ったモデルの入力形式。
#[derive(Clone, Copy)]
pub struct FixedBatchSignature(InputFormat, BasicInputType);

impl FixedBatchSignature {
    /// CPU セッションで入力形式を調べる。方策を使わない場合は値だけのモデルも許す。
    pub fn probe(cfg: &OnnxConfig, policy: bool) -> Result<Self> {
        Self::probe_with_output_check(cfg, policy, |_| Ok(()))
    }

    /// 入力形式の判定に使う CPU セッションで、呼び出し側の出力要件も検査する。
    pub fn probe_with_output_check(
        cfg: &OnnxConfig,
        policy: bool,
        check: impl FnOnce(&Session) -> Result<()>,
    ) -> Result<Self> {
        let session = input_probe_session(cfg)?.map_err(ort_err)?;
        check(&session)?;
        let (format, kind) = input_signature(&session, policy || has_policy_output(&session))?;
        Ok(Self(format, kind))
    }

    /// トークンの行幅を含む入力形式。
    pub fn format(self) -> InputFormat {
        self.0
    }

    /// f32 の基本 plane を受け取り、モデルが要求する表現に変換する固定幅のランナーを作る。
    pub fn plane_runner(
        self,
        cfg: &OnnxConfig,
        options: &ModelOptions,
        policy: bool,
        level: Option<u8>,
    ) -> Result<FixedPlaneRunner> {
        anyhow::ensure!(self.0 == InputFormat::Basic, "expected basic planes");
        let runner = match self.1 {
            BasicInputType::Float => {
                BasicGraph::Float(FixedBatchRunner::new(cfg, options, self.0, policy, level)?)
            }
            kind => BasicGraph::Byte(FixedBatchRunner::build(
                cfg,
                options,
                (self.0, kind),
                FixedModel::Explicit { policy },
                TensorRtBuild {
                    cuda_graph: true,
                    level,
                },
            )?),
        };
        Ok(FixedPlaneRunner {
            runner,
            io: BasicIo::new(cfg.batch_size, self.1)?,
        })
    }
}

/// f32・u8・ビット詰めの基本 plane 用の固定幅ランナー。捕捉と実行は同じスレッドで行う。
pub struct FixedPlaneRunner {
    runner: BasicGraph,
    io: BasicIo,
}

impl FixedPlaneRunner {
    /// 固定幅まで埋めた基本 plane を渡し、先頭の実データ rows 行だけを受け取る。
    pub fn run<R>(
        &mut self,
        [first, second]: [&[f32]; 2],
        rows: usize,
        consume: impl FnOnce(&[f32], Option<&[f32]>) -> R,
    ) -> Result<R> {
        let runner = match &mut self.runner {
            BasicGraph::Float(runner) => return runner.run([first, second], rows, consume),
            BasicGraph::Byte(runner) => runner,
        };
        anyhow::ensure!(
            first.len() == runner.rows() * FEATURES1_SIZE
                && second.len() == runner.rows() * FEATURES2_SIZE,
            "incorrect fixed batch input length"
        );
        let planes = BasicPlanes {
            first,
            second,
            keys: None,
        };
        let inputs = match &mut self.io {
            BasicIo::LegacyByte([a, b]) => {
                planes.write_bytes(a, b);
                [a.as_slice(), b.as_slice()]
            }
            BasicIo::Packed([a, b]) => {
                planes.write_packed(a, b);
                [a.as_slice(), b.as_slice()]
            }
            BasicIo::LegacyFloat => unreachable!(),
        };
        runner.run(inputs, rows, consume)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_checks_cover_only_real_rows_before_consumption() -> Result<()> {
        let mut logits = vec![f32::NAN; 3 * MAX_MOVE_LABEL_NUM];
        let mut run = |score: f32, last: f32| {
            receive_outputs(
                &mut [f32::NAN; 3],
                Some(&mut logits),
                2,
                |name, target| {
                    if name == "output_value" {
                        target.copy_from_slice(&[0.5, score]);
                    } else {
                        target.fill(0.);
                        target[2 * MAX_MOVE_LABEL_NUM - 1] = last;
                    }
                    Ok(())
                },
                |_, _| (),
            )
        };
        run(1., -1.)?;
        assert!(run(0., f32::NAN).is_err());
        assert!(run(1.01, 0.).is_err());
        Ok(())
    }

    fn output_bits(values: &[f32], policy: Option<&[f32]>) -> Vec<(u32, Vec<u32>)> {
        let logits = policy.unwrap();
        values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let row = &logits[i * MAX_MOVE_LABEL_NUM..(i + 1) * MAX_MOVE_LABEL_NUM];
                (v.to_bits(), row.iter().map(|x| x.to_bits()).collect())
            })
            .collect()
    }

    fn next_word(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    #[test]
    #[ignore = "requires CUDA 12, TensorRT, ORT_DYLIB_PATH and RSHOGI_DL_BASIC_ONNX (f32 planes)"]
    fn graph_replays_match_the_same_cached_engine_without_capture() -> Result<()> {
        let model_path = std::env::var("RSHOGI_DL_BASIC_ONNX")?;
        let root = std::env::temp_dir().join(format!(
            "rshogi-fixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let options = ModelOptions::default();
        let build = TensorRtBuild::for_format(InputFormat::Basic);
        let mut state = 42;
        let mut runners = Vec::new();
        for width in [4, 2] {
            let cfg = OnnxConfig {
                model_path: model_path.clone().into(),
                gpu_id: 0,
                batch_size: width,
                use_tensorrt: true,
                tensorrt_cache: Some(root.clone()),
                tensorrt_batch_profiles: Vec::new(),
                tensorrt: Default::default(),
                intra_threads: 1,
                gpu_provider: GpuProvider::Cuda,
            };
            let mut plain = FixedBatchRunner::<f32, 2>::build(
                &cfg,
                &options,
                (InputFormat::Basic, BasicInputType::Float),
                FixedModel::Explicit { policy: true },
                build,
            )?;
            let mut cases: Vec<(_, _, Vec<_>)> = Vec::new();
            for rows in [width, width, width, width, width - 1] {
                let mut first = vec![0f32; width * FEATURES1_SIZE];
                let mut second = vec![0f32; width * FEATURES2_SIZE];
                for x in &mut first {
                    *x = f32::from(next_word(&mut state) % 16 == 0);
                }
                for plane in second.as_chunks_mut::<81>().0 {
                    plane.fill(f32::from(next_word(&mut state) % 8 == 0));
                }
                let expected = plain.run([&first, &second], width, output_bits)?;
                if let Some((_, _, previous)) = cases.last() {
                    assert_ne!(&expected[..rows], &previous[..rows]);
                }
                cases.push((first, second, expected));
            }
            drop(plain);
            let mut graph = FixedBatchRunner::<f32, 2>::new(
                &cfg,
                &options,
                InputFormat::Basic,
                true,
                build.level,
            )?;
            let tail = cases.pop().unwrap();
            for (first, second, expected) in cases {
                assert_eq!(graph.run([&first, &second], width, output_bits)?, expected);
            }
            runners.push((graph, tail));
        }
        for (mut graph, (first, second, expected)) in runners {
            let rows = graph.rows() - 1;
            assert_eq!(graph.run([&first, &second], rows, output_bits)?, expected[..rows]);
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
