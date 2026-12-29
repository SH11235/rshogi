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

struct GraphInput<T: PrimitiveTensorElementType + std::fmt::Debug> {
    device: Tensor<T>,
    staged: Tensor<T>,
}

/// 固定幅の TensorRT セッションと CUDA Graph の入出力を所有する。幅ごとに独立して構築する。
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
            policy,
            TensorRtBuild {
                cuda_graph: true,
                level,
            },
            |cfg, format| tensorrt_engine_cache_dir(cfg, format, options.tensorrt_workspace_bytes),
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
        Self::build(cfg, options, signature, true, build, |_, _| Ok(cache_dir.map(Path::to_owned)))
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
            anyhow::ensure!(N == 1 && ty == expected, "incorrect fixed token input type or count");
            (["tokens"; N], std::array::from_fn(|_| Shape::from([rows, width])))
        } else {
            anyhow::ensure!(
                N == 2 && ty == kind.element_type(),
                "incorrect fixed plane input type or count"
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
        policy: bool,
        build: TensorRtBuild,
        cache: impl FnOnce(&OnnxConfig, InputFormat) -> Result<Option<PathBuf>>,
    ) -> Result<Self> {
        validate_settings(cfg, options, build.level)?;
        let rows = cfg.batch_size;
        let (names, shapes) = Self::layout(signature, rows)?;
        let copies = CudaCopies::new()?;
        copies.activate(cfg.gpu_id)?;
        let signature = (with_position_rules(signature.0, Default::default()), signature.1);
        let session =
            create_session(cfg, options, signature, rows..=rows, build, |cfg, format| {
                Ok(cache(cfg, format)?.map(|root| fixed_cache(&root, rows, build.level)))
            })?
            .inner;
        let has_policy = session.outputs().iter().any(|o| o.name() == "output_policy");
        validate_model_outputs(&session, rows, signature.0, policy || has_policy)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> OnnxConfig {
        OnnxConfig {
            model_path: "model.onnx".into(),
            gpu_id: 0,
            batch_size: 4,
            use_tensorrt: true,
            tensorrt_cache: None,
            tensorrt_batch_profiles: Vec::new(),
            tensorrt: Default::default(),
            intra_threads: 1,
            gpu_provider: GpuProvider::Cuda,
        }
    }

    #[test]
    fn fixed_settings_and_cache_separate_widths_and_builder_levels() -> Result<()> {
        let mut cfg = config();
        let options = ModelOptions::default();
        let root = Path::new("cache");
        let mut paths = std::collections::HashSet::new();
        for rows in [2, 4] {
            cfg.batch_size = rows;
            for level in [None, Some(0), Some(2), Some(5)] {
                if cfg!(any(target_os = "linux", windows)) {
                    validate_settings(&cfg, &options, level)?;
                }
                assert!(paths.insert(fixed_cache(root, rows, level)));
            }
        }
        assert!(validate_settings(&cfg, &options, Some(6)).is_err());
        cfg.tensorrt_batch_profiles.push(2);
        assert!(validate_settings(&cfg, &options, None).is_err());
        cfg.tensorrt_batch_profiles.clear();
        cfg.use_tensorrt = false;
        assert!(validate_settings(&cfg, &options, None).is_err());
        cfg.use_tensorrt = true;
        cfg.gpu_id = -1;
        assert!(validate_settings(&cfg, &options, None).is_err());
        cfg.gpu_id = 0;
        cfg.batch_size = 1;
        assert!(validate_settings(&cfg, &options, None).is_err());
        Ok(())
    }

    #[test]
    fn fixed_inputs_match_the_profile_and_can_move_to_a_worker() -> Result<()> {
        fn assert_send<T: Send>() {}
        assert_send::<FixedBatchRunner<f32, 2>>();
        let basic = (InputFormat::Basic, BasicInputType::Float);
        let (names, shapes) = FixedBatchRunner::<f32, 2>::layout(basic, 4)?;
        assert_eq!(names, ["input1", "input2"]);
        assert_eq!(shapes.map(|s| s.num_elements()), [4 * FEATURES1_SIZE, 4 * FEATURES2_SIZE]);
        let tokens = (InputFormat::StmTokensV1, BasicInputType::Float);
        let (names, shapes) = FixedBatchRunner::<i64, 1>::layout(tokens, 4)?;
        assert_eq!(names, ["tokens"]);
        assert_eq!(shapes[0].as_ref(), &[4, crate::tokens::TOKEN_COUNT as i64]);
        assert!(FixedBatchRunner::<u8, 1>::layout(tokens, 4).is_err());
        assert!(FixedBatchRunner::<f32, 1>::layout(basic, 4).is_err());
        Ok(())
    }

    #[test]
    fn value_only_download_ignores_padding_and_omits_policy() -> Result<()> {
        assert_eq!(output_shapes(false), [("output_value", vec![1])]);
        assert_eq!(output_shapes(true), [("output_policy", vec![2187]), ("output_value", vec![1])]);
        let mut values = [f32::NAN; 4];
        let mut calls = 0;
        receive_outputs(
            &mut values,
            None,
            2,
            |name, target| {
                assert_eq!(name, "output_value");
                calls += 1;
                target.copy_from_slice(&[0., 1.]);
                Ok(())
            },
            |v, p| {
                assert_eq!(v, [0., 1.]);
                assert!(p.is_none());
            },
        )?;
        assert_eq!(calls, 1);
        assert!(values[2..].iter().all(|v| v.is_nan()));
        Ok(())
    }

    #[test]
    fn output_checks_cover_only_real_rows_before_consumption() -> Result<()> {
        let mut logits = vec![f32::NAN; 4 * MAX_MOVE_LABEL_NUM];
        let mut run = |score: f32, last: f32| {
            receive_outputs(
                &mut [0.; 4],
                Some(&mut logits),
                2,
                |name, target| {
                    if name == "output_value" {
                        target.copy_from_slice(&[0.5, score]);
                    } else {
                        assert_eq!(name, "output_policy");
                        assert_eq!(target.len(), 2 * MAX_MOVE_LABEL_NUM);
                        target.fill(0.);
                        *target.last_mut().unwrap() = last;
                    }
                    Ok(())
                },
                |_, p| p.unwrap().len(),
            )
        };
        assert_eq!(run(1., -1.)?, 2 * MAX_MOVE_LABEL_NUM);
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(run(0., invalid).unwrap_err().to_string(), "non-finite policy logits");
        }
        for invalid in [-0.01, 1.01, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(run(invalid, 0.).unwrap_err().to_string(), "invalid expected score");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires CUDA 12, TensorRT, ORT_DYLIB_PATH and RSHOGI_DL_BASIC_ONNX (f32 planes)"]
    fn graph_replays_match_the_same_cached_engine_without_capture() -> Result<()> {
        let mut cfg = config();
        cfg.model_path = std::env::var("RSHOGI_DL_BASIC_ONNX")?.into();
        let root = std::env::temp_dir().join(format!(
            "rshogi-fixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()
        ));
        std::fs::create_dir(&root)?;
        cfg.tensorrt_cache = Some(root.clone());
        let options = ModelOptions::default();
        let signature = (InputFormat::Basic, BasicInputType::Float);
        let engine_files = || -> Result<std::collections::BTreeMap<PathBuf, u64>> {
            let mut files = std::collections::BTreeMap::new();
            for entry in std::fs::read_dir(fixed_cache(&root, cfg.batch_size, None))? {
                let path = entry?.path();
                if path.extension().is_some_and(|ext| ext == "engine") {
                    files.insert(path.clone(), file_hash(&path)?);
                }
            }
            anyhow::ensure!(!files.is_empty(), "no cached TensorRT engine");
            Ok(files)
        };
        let mut first = vec![0.; cfg.batch_size * FEATURES1_SIZE];
        let mut second = vec![0.; cfg.batch_size * FEATURES2_SIZE];
        let mut plain = FixedBatchRunner::<f32, 2>::build(
            &cfg,
            &options,
            signature,
            true,
            TensorRtBuild::for_format(signature.0),
            |_, _| Ok(cfg.tensorrt_cache.clone()),
        )?;
        let copy = |v: &[f32], p: Option<&[f32]>| {
            v.iter().chain(p.unwrap()).map(|x| x.to_bits()).collect::<Vec<_>>()
        };
        let mut expected = Vec::new();
        let counts = [4, 4, 4, 4, 1, 3, 2, 4];
        for (i, rows) in counts.into_iter().enumerate() {
            first[i * 83] = 1.;
            second[i * 81] = 1.;
            expected.push(plain.run([&first, &second], rows, copy)?);
        }
        drop(plain);
        let engines = engine_files()?;
        let mut graph = FixedBatchRunner::<f32, 2>::new(&cfg, &options, signature.0, true, None)?;
        first.fill(0.);
        second.fill(0.);
        for (i, rows) in counts.into_iter().enumerate() {
            first[i * 83] = 1.;
            second[i * 81] = 1.;
            assert_eq!(graph.run([&first, &second], rows, copy)?, expected[i]);
        }
        drop(graph);
        assert_eq!(engines, engine_files()?);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
