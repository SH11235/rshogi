<!-- i18n-source: 79c8813b1765f42fe3f7c6dd08708e874f320cf9 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-dl

这是一个共享将棋 policy/value 推理功能的库。基本格式的输入为 `input1 [B,62,9,9]`（双方棋子的布局、控制格与控制数）和 `input2 [B,57,9,9]`（双方的持驹以及是否被将军）。两者均将行棋方的特征排在前面。输出为结合移动方向、升变、打入以及目标格的 2187 个 policy logits，以及行棋方的获胜概率。可以加载采用此格式的 dlshogi 分发 ONNX 模型。不接受包含入玉特征的其他格式模型。

`Evaluator` 仅对单个棋盘局面进行推理。对合法着法应用 softmax、根据着法历史进行终局判定以及搜索统计均由调用方负责。不支持 NNUE 评估文件。

`cache::CachedEvaluator` 是一个固定容量的 wrapper，用于保存所声明输入格式的全部元素和原始输出。基本格式以所有 plane 的 bit 序列作为 key，token 格式以全部 96 byte 作为 key，即使发生 hash 冲突也会比对完整输入。如果设为 0 MiB，则会跳过输入构造直接委托给底层执行。请将其与拥有模型和 provider 的 evaluator 一同构建，更换时请连同 wrapper 一起重新创建。它不保存依赖历史的终局值或搜索统计。请将其用于仅依赖所声明输入、且对相同输入返回相同输出的 backend。

向 `CachedEvaluator::with_storage` / `with_batch_capacity_and_storage` 传入 `PolicyStorage::LegalMoves` 后，每条记录仅保存合法着法的 label、logit 和 value。完整输入的比对方式不变，且仅在合法着法的排列顺序也一致时才视为 hit。可变长度的条目按写入顺序存放在环形区域中，并从最旧的条目开始覆盖。这种存储方式仅在 `Evaluator::evaluate_legal` / `evaluate_encoded_batch_legal`（由调用方传入合法着法的 label，并仅读取对应位置 logit 的 API）中复用。返回全部输出的 `evaluate` / `evaluate_encoded_batch` 会直接委托给 backend。在默认的 `PolicyStorage::FullPolicy` 下，合法着法 API 也会直接使用全输出的缓存。

basic 的 batch 输入会保留每行的完整 key，复用时仅重写发生变化的特征。缓存的查询与写入共享同一个 key。

`InputBuffer::encode` 会生成局面的完整输入，并返回只读的 `EncodedInput`。
在支持 `Evaluator::evaluate_encoded` 的 backend 中，发生 cache miss 时不会重新构造输入，而是直接用于推理。
不支持该方法的 backend 会保持输出不变并返回 `None`，此时缓存会将用于 encode 的同一局面传递给旧的 `evaluate`。
格式不匹配或推理失败时会返回错误，不会通过旧 API 重试。在重新 encode buffer 之前，请先结束对 view 的使用。
`CachedEvaluator` 本身的 `evaluate_encoded` 会返回表示不支持的 `None`。由于直接转发到 backend 会绕过 cache 比对与统计，使用 cache 的调用方请将局面传递给 `evaluate`。

`ModelEvaluator::evaluate_values` 按最大 batch 切分局面，仅返回行棋方的期望得分。
`evaluate_with_policy_iter` 接收 `IndexedParallelIterator<Item = &Position>`，按输入顺序追加写入不超过最大 batch 数量的局面的 value 和 policy。现有的 slice 形式的 `evaluate_with_policy` 同样可以使用。
并行 iterator 在 encode 时不会创建局面或引用的中间数组。返回的值为概率，向 cp 的转换由调用方完成。

`InputBatchBuffer::new(format, capacity)` 会一次性分配相同格式的扁平输入数组。通过 `push` 对局面进行 encode，或通过 `push_encoded` 添加已有的完整输入，然后将 `view()` 返回的 `EncodedBatch` 传递给 `evaluate_encoded_batch`。value 需准备与局面数相等的元素数，policy 需准备局面数 × 2187 个元素。空 batch 将以空输出接收处理。在修改 buffer 之前，请先结束对 view 的使用。

是否支持 batch 推理可通过 `encoded_batch_capacity()` 确认。仅声明 `input_format()` 并不代表支持 batch。ORT backend 最高支持到所配置的最大 batch size，并在检查所有输出的 shape 和有限性后再复制到输出中。格式、容量或输出长度不匹配以及推理失败都会返回错误，且不会修改调用方的输出。

使用 cache 的 batch 调用需通过 `CachedEvaluator::with_batch_capacity(inner, cache_mib, capacity)` 进行准备。即使 `cache_mib = 0`，也要求 backend 声明输入格式以及对 batch 的支持。系统会比对全部输入，仅将 miss 的部分合并为一次 backend 调用。不会对重复的 miss 进行去重。系统会先校验全部 miss 的输出，再按请求顺序写入 cache；发生失败时，会保持 cache 和调用方的输出不变。`new()` 不会分配 batch 区域，而是使用传统的 scalar API。

`CachedEvaluator::allocated_bytes()` 表示计入 scalar cache 的 MiB 预算内的区域。额外的全输出 staging、miss 输入、key 和索引可通过 `CachedEvaluator::batch_allocated_bytes()` 单独查看。调用方拥有的输入区域可通过 `InputBatchBuffer::allocated_bytes()` 查看，不计入上述 wrapper 的统计中。`CacheStats.requests` 和 `hits` 均为局面数，`nn_calls` 为实际的 backend 调用次数。在 batch 模式下，不满足 `requests = hits + nn_calls`。`nn_positions()` 为传递给 backend 的局面数，失败的调用也会计入。`reset_stats()` 和 `clear()` 会重置以上所有统计。失败时的 `requests` 包含通过校验的尝试局面数，而 `hits` 仅统计正常返回的局面。

默认 feature 不依赖 GPU 或 ONNX Runtime。启用 `onnx` feature 后可使用 ORT backend。请在 `ORT_DYLIB_PATH` 中指定支持 ONNX Runtime API 24 的共享库。当 `OnnxConfig` 的 device 为非负数时使用 CUDA，为负数时使用 CPU。若将 `gpu_provider` 指定为 `GpuProvider::DirectMl`，则非负的 device 会在 Windows 上通过 DirectML 执行。如需使用 TensorRT，必须显式选择，并将 engine cache 保存到与所用模型和运行环境相对应的位置。

指定 `--features onnx,cuda-pinned-output` 后，CUDA EP 的 policy 和 value 输出将使用 pinned host memory。默认关闭。CPU 和 TensorRT 使用普通的主机内存。

指定 `--features onnx,cuda-basic-single-row-session` 后，在基本 plane 输入的 CUDA 推理中，会将单局面的调用拆分到专用会话中执行。该选项适用于最大 batch 大小为 2 及以上的配置。由于初始化时会再次加载模型，会对启动时间和内存占用产生影响。在启用了 ORT 性能分析的配置下，仍使用单一会话。

系统会校验输入名称、shape、dtype 以及输出的 shape，要求 value 为有限的 `[0,1]` 值，policy 为有限的 logits。请使用已经对 value 应用了 sigmoid 的模型。由于仅凭 shape 无法判断模型的语义，请同时确认模型来源处的规范说明。

可以按 SFEN 以 JSONL 格式导出特征、所有合法着法标签以及推理输出。

```bash
cargo build --release -p rshogi-dl --features onnx --example evaluate
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/evaluate /path/to/model.onnx 0 < positions.sfen
```

不包含模型分发。模型的获取、使用及再分发条件请向各分发方确认。

## 有限次数的性能测量

`benchmark` 示例程序会将 SFEN 读取、evaluator 构建、warmup 和迭代处理的耗时分别以 JSON 格式输出。标准输入最多 1024 行、每行最多 4096 bytes，若为空则使用初始局面。输入解析不计入迭代时间。`--iterations` 是遍历整个 corpus 的次数，`--warmup` 是测量前的遍历次数。各区间的请求数最多为 1000 万。

```bash
cargo build --release -p rshogi-dl --example benchmark
target/release/examples/benchmark encode-tokens --iterations 10000 < positions.sfen
target/release/examples/benchmark cache-tokens --cache-mib 64 --iterations 10000 < positions.sfen

cargo build --release -p rshogi-dl --features onnx --example benchmark
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/benchmark onnx --model /path/to/model.onnx --device 0 --batch-size 8 --warmup 10 --iterations 100 < positions.sfen
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --iterations 100 < positions.sfen
target/release/examples/benchmark onnx-batch-cache --model /path/to/model.onnx --device 0 --batch-size 8 --cache-mib 64 --iterations 100 < positions.sfen
```

| mode | 测量对象 |
|---|---|
| `encode-basic` / `encode-tokens` | 仅构造基本特征 / token |
| `cache-basic` / `cache-tokens` | 使用低开销的确定性合成 evaluator 进行缓存处理。并非 NN 推理速度 |
| `onnx` | 构造真实模型的输入、调用 ORT、获取 CPU 输出。`--batch-size` 最大为 256 |
| `onnx-cache` | 封装真实模型的缓存处理。batch size 为 1 |
| `onnx-batch-cache` | 构造输入、查询 batch 缓存、对 miss 项进行批量推理。`--batch-size` 最大为 256 |

缓存模式的 `cold` 是指 warmup 后清空全部条目再遍历 1 次 corpus 的时间，`measured` 是随后反复遍历 corpus 的时间。清空耗时不计入其中。由于 corpus 中的重复输入或 hash 冲突会影响 hit/miss，请不要仅凭区间名称判断，而是查看 `cold_stats` / `measured_stats` 中的实际请求数、backend 调用次数和 hit 次数。`--cache-mib 0` 作为不使用缓存的对照组。scalar 缓存模式下的 `--reuse-encoded false` 会停止转发到 encoded API，用于在同一二进制文件中与 cache miss 的旧路径进行对比。默认值为 `true`，在关闭缓存或不支持的 backend 上无效。

通用的默认值为 `--iterations 100 --warmup 10 --batch-size 1 --cache-mib 64`。ONNX 模式的默认值为 `--device -1` (CPU) 和 `--cuda-tf32 true`，设为 `false` 时会禁用 CUDA TF32。ONNX 模式的 `--threads N` 指定 ONNX Runtime 在单个算子内部使用的线程数（`OnnxConfig.intra_threads`，默认为 1），仅在指定时才会在 JSON 中输出 `threads`。由于 `onnx` / `onnx-batch-cache` 的末尾 batch 大小为 corpus 的剩余条目数，若要按指定的 batch size 测量，请使输入条目数为其整数倍。

`setup_seconds` 为 evaluator / buffer 的构建时间，`input_seconds` 为等待标准输入和解析 SFEN 的时间。`onnx-cache` / `onnx-batch-cache` 的模型加载时间会单独输出为 `model_setup_seconds`。`measured.seconds` 是包含同步推理结果返回到 CPU 在内的挂钟时间，而非单纯的 GPU kernel 耗时。JSON 中的 `checksum` 仅用于消费输出，并非用于判定模型正确性或棋力的指标。由于结果包含共享机器上的 CPU 竞争和 GPU 频率波动，请在相同的输入、build profile 和运行条件下重复测量并对比。

`onnx-batch-cache` 会将输入 encode 计入迭代时间，并在计时前分配所有可复用的 buffer。即使指定 `--cache-mib 0` 也会走相同的 batch API。`cold_nn_positions` / `measured_nn_positions` 是实际传递给 backend 的局面数，`batch_allocated_bytes` 是 wrapper 的额外空间，`input_allocated_bytes` 是调用方的输入空间。

`model_probe` 可通过在末尾传入 `encoded` 参数来验证借用输入的 scalar API，传入 `encoded-batch` 来验证借用输入的 batch API。默认使用原有的 Position batch API。

```bash
cargo build --release -p rshogi-dl --features onnx --example model_probe
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded < positions.sfen
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded-batch < positions.sfen
```

在末尾追加 `basic` 或 `tokens` 可以覆盖输入格式，从而验证格式不匹配时的拒绝行为。

### 两种推理配置的输出差异

`model_probe compare` 会使用基准 (reference) 和目标 (candidate) 两种配置对标准输入的 SFEN 进行推理，并将输出差异以单行 JSON 的形式输出。用于更改精度、执行设备或重新转换模型时，在同一标尺下检验差异。

```bash
target/release/examples/model_probe compare \
  --reference-model /path/to/model.onnx --reference-device 0 --reference-precision fp32 \
  --candidate-precision tensorrt-fp16 --tensorrt-cache /path/to/engine-cache \
  --batch-size 16 --max-legal-total-variation 0.01 --max-value-diff 0.005 --max-top-mismatches 0 < positions.sfen
```

| 选项 | 默认 | 说明 |
|---|---|---|
| `--reference-model` | (必填) | 基准 ONNX 模型 |
| `--reference-device` | -1 | 基准设备。负数为 CPU，0 及以上为 CUDA 的 GPU 编号 |
| `--reference-precision` | `fp32` | `fp32` (CPU，或关闭 TF32 的 CUDA)、`tf32` (CUDA 的默认配置)、`tensorrt-fp16` |
| `--candidate-model` / `--candidate-device` | 与基准相同 | 目标 ONNX 模型和设备 |
| `--candidate-precision` | `fp32` | 目标精度 |
| `--batch-size` | 16 | 单次推理传入的局面数上限。末尾的 batch 为剩余的局面数 |
| `--tensorrt-cache` | 无 | `tensorrt-fp16` 的 engine 缓存保存路径 |
| `--max-value-diff` / `--max-legal-total-variation` / `--max-policy-diff` / `--max-top-mismatches` | 无 | 对应指标的上限。若有任一项超出则以退出码 1 结束 |

| 输出 | 含义 |
|---|---|
| `value_max_abs` / `value_mean_abs` | value 绝对差的最大值和平均值 |
| `legal_total_variation_max` / `legal_total_variation_mean` | 仅对合法着法执行 softmax 后所得概率的总变差距离的最大值和平均值 |
| `legal_top_mismatches` | 合法着法中 logit 最大的着法与基准不一致的局面数 |
| `policy_max_abs` | 全部 2187 个 logits 的最大绝对差 (包含非合法着法的标签) |
| `positions` / `positions_without_legal_moves` | 参与比较的局面数，以及因无合法着法而未计入概率比较的局面数 |
| `passed` / `failures` | 上限校验结果及超出上限的项目 |

由于边读取局面边按 batch 进行比较，局面数没有上限。因为会同时加载两种配置，GPU 内存会占用 2 个模型的用量。当两种配置相同时、SFEN 无效时或输出中出现非有限值时，程序将以错误退出。`tensorrt-fp16` 适用于 token 输入的模型。

`model_probe` 的 `parallel` 使用有序并行 iterator API，`values` 使用 value-only API。`values` 最多按每批 `MAX_BATCH` 推理 1024 个局面，输出的 JSON 中 `policy` 为空数组。这些模式下不能指定输入格式覆盖。

## 预先构建 TensorRT 引擎

`tensorrt_engine` 示例程序会使用 token 格式和基本格式的模型，执行 1 行和最大 batch 的推理。它会将按配置划分的目录中的非空 `.engine` 文件作为会话可能已生成或复用的候选文件输出到标准输出。每行中的 `new` 表示新建，`updated` 表示大小或修改时间发生变化，`existing` 表示运行前已存在的候选文件。即使只有已存在的候选文件，也会显示相应说明并视为成功。无法确定单个文件是否实际用于本次推理。在模型加载完成之前，请勿替换模型文件。

```bash
cargo build --release -p rshogi-dl --features onnx --example tensorrt_engine
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/tensorrt_engine /path/to/model.onnx 0 16 /path/to/engine-cache --per-configuration
```

参数顺序为 `MODEL DEVICE MAX_BATCH CACHE_DIR`。前 3 个参数分别传入与 USI 的 `DNN_Model`、`Device`、`DNN_Batch_Size` 相同的值。预先构建时始终使用按配置划分的缓存（`--per-configuration` 可省略）。对局时请在 `TensorRTCacheDir` 中指定相同的 `CACHE_DIR`，并将 `TensorRTCachePerConfiguration=true`。如果仅替换了外部权重文件，请使用另一个 `CACHE_DIR`。`--cuda-graph` 对应 `TensorRTGraph=true`，`--timing-cache` 对应 `TensorRTTimingCache=true`，`--context-memory-sharing` 对应 `TensorRTContextMemorySharing=true`，`--layer-norm-fp32` 对应 `TensorRTLayerNormFP32=true`。由于配置不同会导致引擎重新构建，请保持与对局时使用的设置一致。有多块 GPU 时，请针对每个 `DEVICE` 各执行一次。

`ModelEvaluator::with_tensorrt_graph` 在基本格式（float / u8）和 token 格式下使用专用于最大 batch 的 CUDA Graph 会话。需要 TensorRT、CUDA 12 runtime 以及 2 及以上的 batch 上限。填充后的执行批量小于最大 batch 时，会使用常规的 TensorRT 会话执行。启用 `ModelOptions::pad_to_graph` 后，会复制首个局面以填充至最大 batch，并仅返回实际局面的 policy 和 value。也可以通过 `ModelOptions::min_batch` 指定最小执行批量。同时使用额外的 TensorRT batch profile 与 CUDA Graph 会导致错误。

## policy 输出的校验方式

ONNX policy 输出的有限性校验默认以 64 个元素为一组进行扫描，并在遇到包含异常值的块时提前终止。启用 `policy-validation-reduction` feature 后，即使存在异常值也会扫描全部待校验内容。如需使用，请在构建时指定 `--features onnx,policy-validation-reduction`。

## forward 的阶段诊断

`inference-diagnostics` feature 为 `Evaluator::inference_timings()` 添加了定长且实现 Copy 的累积 snapshot。支持 ORT backend、ModelEvaluator 与 CachedEvaluator，不支持的 evaluator 返回 None。在未启用该 feature 的构建中，不会编译额外的 timer、counter 与 snapshot API。

```bash
cargo build --release -p rshogi-dl --features onnx,inference-diagnostics --example benchmark
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --warmup 10 --iterations 100 < positions.sfen
```

`InferenceTimings` 保存自 evaluator 构建以来的 `forward_calls`、`forward_failures`、`positions`，以及按 `InferenceStage` 顺序排列的 7 个阶段的 `calls`、`errors` 和 `nanoseconds`。calls 表示进入该阶段的次数，而非输入 bind 时各个 API 的调用次数。positions 也包含失败的 forward 所处理的局面。各数值在 u64::MAX 处饱和。通过 `checked_since(before)` 可计算同一 evaluator 的 snapshot 差值，若 counter 出现回退则返回 None。缓存的 clear / reset_stats 不会重置这些累积值。

| 阶段 | 包含的处理 |
|---|---|
| tensor_refs | 构建输入 TensorRef，以及用于 u8 模型的输入转换 |
| binding_setup | 构建输出 MemoryInfo 与 binding |
| input_bind | 全部输入的 bind |
| output_bind | 全部输出的 bind |
| run_binding | ORT run_binding 与输出获取 wrapper |
| output_validation_copy | forward 内的 shape 与有限性检查及输出 copy |
| cleanup | 释放输出、binding、MemoryInfo 与输入 TensorRef |

basic / token 的 Position、value-only、有序并行 iterator、encoded scalar 与 encoded batch 均针对各格式共用的 forward 进行计时。不包含输入 encode、将 token 转换为 i64、缓存查找、scalar adapter 的额外 copy 以及模型加载。进入 forward 之前的参数错误与空 batch 也不计入统计。forward 内部的 Result 错误会记录失败阶段，以及对截至该时刻已构建 resource 的 cleanup。copy 之前的 shape 与有限性检查保持不变。

benchmark 中的 `inference_timings.warmup` / `cold` / `measured` 分别是各既有阶段前后的 snapshot 差值。若全部为缓存命中，forward 的增量为 0。不支持的 evaluator 为 null，没有独立 cold 阶段的 `onnx` mode 的 cold 也为 null，不会为诊断而额外执行 forward。

所有阶段测得的都是可能包含同步与传输的挂钟时间。请勿将 input/output bind 视为纯粹的 host 处理时间，也不要将 run_binding 或 ORT 的 Node profile 视为单纯的 GPU kernel 耗时。由于 timer 本身也存在开销，请勿将诊断构建的耗时与常规构建的耗时直接等同比较。

在 Unix 上启用了 ONNX feature 的 example 会在释放推理 session 并 flush stdout/stderr 后退出进程，以规避 ORT 的 process-global 退出处理。发生执行错误或 flush 失败时，将以非 0 状态码退出。

### 单独测量基本格式的推理

`inference_call` 从无让子的初始局面出发，使用固定 seed 选择合法着法，准备实际局面的已编码 batch。经过 5 次预热后，重复执行指定次数的 forward，并以 µs 为单位输出各阶段与整次调用的平均值。局面生成与编码仅在测量前执行一次，并作为单独数值输出。请通过 `ORT_DYLIB_PATH` 和 `LD_LIBRARY_PATH` 指定 ORT 及 CUDA、TensorRT 库。

```bash
cargo build --release -j 4 -p rshogi-dl --features onnx,inference-diagnostics --example inference_call
target/release/examples/inference_call /path/to/model.onnx /path/to/trt-cache 80 500 --capacity 128
```

将第 2 个参数设为缓存路径时，将在 GPU 0 上使用 TensorRT FP16 和 CUDA EP。`--capacity` 指定最大推理宽度，省略时与执行宽度一致。默认情况下，1 到最大宽度由 1 个 TensorRT 优化配置（optimization profile）处理。例如指定 `--capacity 96 --profiles 16,32,48,64` 时，会划分为 1–16、17–32、33–48、49–64、65–96 行这几个区间，各区间的最优宽度为其上限。模型加载时会为每个区间创建会话，推理时根据输入行数选择匹配的会话。上限须以无重复升序的正整数指定，且全部小于 `--capacity`。在 Rust API 中通过 `OnnxConfig::tensorrt_batch_profiles` 进行配置。此配置仅适用于基本格式的 TensorRT 模型。对于 `TensorRTBatchProfiles` 的每个区间（包括末尾直至最大 batch 的区间），都会为每个推理槽位创建独立的 TensorRT 会话。加载时间与 GPU 内存使用量会随区间数 × `InferenceSlots` 相应增加。将第 2 个参数设为 `cpu` 时，将在 CPU 上运行。添加 `--compare /path/to/reference.onnx` 时，会使用相同执行提供程序的单个优化配置加载参考模型，并在 2 组相同宽度的 batch 上输出 value 与 policy 的按位一致结果及最大绝对差。默认情况下，按位不一致会视为错误。如需允许 FP16 内核之间的差异，可通过 `--compare-tolerance` 指定最大绝对差的容差值。使用 `--profile /path/to/prefix` 运行时会保存 ORT profile，可用于查看各节点的 EP 分配情况。常规测量与 profile 采集请分两次运行。`--profile` 与 `--profiles` 不能同时使用。

如需比较 u8 格式，请在仓库根目录执行以下命令。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py /path/to/model.onnx /path/to/model-u8.onnx
```

这会保留原模型的计算与输出，并将输入替换为 `input1_u8`（`[N,62,9,9]`）和 `input2_u8`（`[N,57,1,1]`）。通过 Cast 还原为 f32，持驹与将军的 plane 则通过 Expand 扩展为 9×9。在 TensorRT 中使用时，预期将包含此 Cast/Expand 的整个计算图全部交由 TensorRT EP 执行。TensorRT 支持此类预处理。如果计算图被拆分，导致动态形状的中间张量成为 TensorRT EP 的输入，可能会造成会话构建失败。1 个局面的输入大小将从 38,556 B 缩减至 5,079 B，引擎会根据 ONNX 的输入类型选择执行路径。转换要求 ONNX IR 4 及以上版本，以及默认域的 opset 8 及以上版本。
