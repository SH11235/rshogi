<!-- i18n-source: c6c4c09e5a5fd5ae65e719b6898c186faa1ddf71 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-dl

本库提供共享的将棋 policy/value 推理功能。基本格式的输入为 `input1 [B,62,9,9]`（双方棋子的位置、控制格与控制数）和 `input2 [B,57,9,9]`（双方的持驹及是否被将军），两者均将行棋方的特征排在前面。输出为由移动方向、升变、打入与目标格组合而成的 2187 个 policy logits，以及行棋方的获胜概率。可以加载 dlshogi 发布的、采用此格式的 ONNX 模型。不接受包含入玉特征的其他格式模型。

`Evaluator` 仅对单个棋盘局面进行推理。对合法着法应用 softmax、根据着法历史进行终局判定以及搜索统计，均由调用方负责。不支持 NNUE 评估文件。

`cache::CachedEvaluator` 是一个容量固定的 wrapper，用于保存所声明输入格式的全部元素和原始输出。基本格式以所有 plane 的 bit 序列作为 key，token 格式以全部 96 byte 作为 key，即使发生 hash 冲突也会比对完整输入。若设为 0 MiB，则会跳过输入构造，直接委托底层执行。它应与持有模型和 provider 的 evaluator 一同构建，更换时连同 wrapper 一并重新创建。不会保存依赖历史的终局值或搜索统计。请将其用于仅依赖所声明输入、且对相同输入返回相同输出的 backend。

向 `CachedEvaluator::with_storage` / `with_batch_capacity_and_storage` 传入 `PolicyStorage::LegalMoves` 后，每条记录仅保存合法着法的 label、logit 和 value。完整输入的比对方式不变，且仅在合法着法的排列顺序也一致时才视为 hit。变长条目按写入顺序存放在环形区域中，并从最旧的条目开始覆盖。这种存储方式仅在 `Evaluator::evaluate_legal` / `evaluate_encoded_batch_legal`（由调用方传入合法着法 label、仅读取对应位置 logit 的 API）中复用。返回全部输出的 `evaluate` / `evaluate_encoded_batch` 会直接委托给 backend。在默认的 `PolicyStorage::FullPolicy` 下，合法着法 API 也会直接使用全输出缓存。

basic 的 batch 输入会保留每行的完整 key，复用时仅重写发生变化的特征。缓存的查询与写入共享同一个 key。

`InputBuffer::encode` 会生成局面的完整输入，并返回只读的 `EncodedInput`。
在支持 `Evaluator::evaluate_encoded` 的 backend 中，发生 cache miss 时不会重新构造输入，而是直接将其用于推理。
不支持该方法的 backend 会保持输出不变并返回 `None`，此时缓存会将用于 encode 的同一局面传给旧 `evaluate`。
格式不匹配或推理失败时会返回错误，不会通过旧 API 重试。在重新 encode buffer 之前，请先结束对 view 的使用。
`CachedEvaluator` 本身的 `evaluate_encoded` 会返回表示不支持的 `None`。由于直接转发到 backend 会绕过缓存比对与统计，使用缓存的调用方请将局面传递给 `evaluate`。

`ModelEvaluator::evaluate_values` 按最大 batch 切分局面，仅返回行棋方的期望得分。
`evaluate_with_policy_iter` 接收 `IndexedParallelIterator<Item = &Position>`，对不超过最大 batch 数量的局面，按输入顺序追加写入其 value 和 policy。现有的 slice 形式 `evaluate_with_policy` 同样可用。
并行 iterator 在 encode 时不会创建局面或引用的中间数组。返回值为概率，转换为 cp 的操作由调用方完成。

`InputBatchBuffer::new(format, capacity)` 会一次性分配相同格式的扁平输入数组。通过 `push` 对局面进行 encode，或通过 `push_encoded` 添加已有的完整输入，然后将 `view()` 返回的 `EncodedBatch` 传递给 `evaluate_encoded_batch`。value 需准备与局面数相等的元素，policy 需准备局面数 × 2187 个元素。空 batch 可搭配空输出正常受理。在修改 buffer 之前，请先结束对 view 的使用。

是否支持 batch 推理可通过 `encoded_batch_capacity()` 确认。仅声明 `input_format()` 并不代表支持 batch。ORT backend 最高支持到所配置的最大 batch size，并在校验全部输出的 shape 和有限性后再复制到输出中。格式、容量或输出长度不匹配以及推理失败都会返回错误，且不会修改调用方的输出。

使用缓存的 batch 调用需通过 `CachedEvaluator::with_batch_capacity(inner, cache_mib, capacity)` 进行初始化。即使 `cache_mib = 0`，也要求 backend 声明输入格式及对 batch 的支持。调用时会比对全部输入，仅将 miss 的部分合并为一次 backend 调用。不会对重复的 miss 去重。所有 miss 的输出会先经过校验，再按请求顺序写入缓存；发生失败时，会保持缓存与调用方的输出不变。`new()` 不会分配 batch 区域，而是使用原有的 scalar API。

`CachedEvaluator::allocated_bytes()` 表示计入 scalar cache MiB 预算的区域。额外的全输出 staging、miss 输入、key 和索引可通过 `CachedEvaluator::batch_allocated_bytes()` 单独查看。调用方持有的输入区域可通过 `InputBatchBuffer::allocated_bytes()` 查看，不计入上述 wrapper 的统计中。`CacheStats.requests` 和 `hits` 均为局面数，`nn_calls` 为实际的 backend 调用次数。在 batch 模式下，不满足 `requests = hits + nn_calls`。`nn_positions()` 为传递给 backend 的局面数，失败的调用也会计入。`reset_stats()` 和 `clear()` 会重置以上所有统计。失败时的 `requests` 包含通过校验的尝试局面数，而 `hits` 仅统计正常返回的局面。

使用批处理工作区或推理槽位时，`batch_row_histogram()` 按行数升序返回补齐前的行数和调用次数，省略次数为零的项。各行数与调用次数的乘积之和等于 `nn_positions()`。

默认 feature 不依赖 GPU 或 ONNX Runtime。启用 `onnx` feature 后可使用 ORT backend。请在 `ORT_DYLIB_PATH` 中指定支持 ONNX Runtime API 24 的共享库。当 `OnnxConfig` 的 device 为非负数时使用 CUDA，为负数时使用 CPU。若将 `gpu_provider` 指定为 `GpuProvider::DirectMl`，则非负的 device 会在 Windows 上通过 DirectML 执行。如需使用 TensorRT，必须显式选择，并将 engine cache 保存到与所用模型和运行环境对应的位置。

指定 `--features onnx,cuda-pinned-output` 后，CUDA EP 的 policy 和 value 输出将使用 pinned host memory。默认关闭。CPU 和 TensorRT 使用普通主机内存。

指定 `--features onnx,cuda-basic-single-row-session` 后，在基本 plane 输入的 CUDA 推理中，会将单局面调用拆分到专用会话中执行。适用于最大 batch 大小为 2 及以上的配置。由于初始化时会再次加载模型，会对启动时间和内存占用产生影响。在启用 ORT 性能分析的配置下，仍使用单一会话。

系统会校验输入名称、shape、dtype 以及输出 shape，要求 value 为 `[0,1]` 内的有限值，policy 为有限的 logits。请使用已对 value 应用 sigmoid 的模型。由于仅凭 shape 无法判断模型的语义，请同时确认模型来源处的规范说明。

可按 SFEN 以 JSONL 格式导出特征、所有合法着法标签及推理输出。

```bash
cargo build --release -p rshogi-dl --features onnx --example evaluate
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/evaluate /path/to/model.onnx 0 < positions.sfen
```

不包含模型分发。模型的获取、使用及再分发条件请向各分发方确认。

## 有限次数的性能测量

`benchmark` 示例程序会将 SFEN 读取、evaluator 构建、warmup 和迭代处理的耗时分别以 JSON 格式输出。标准输入最多 1024 行，每行最多 4096 bytes；若为空则使用初始局面。输入解析不计入迭代时间。`--iterations` 指定遍历整个 corpus 的次数，`--warmup` 指定测量前的遍历次数。各阶段的请求数最多为 1000 万。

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
| `cache-basic` / `cache-tokens` | 使用低开销的确定性合成 evaluator 进行缓存处理，并非测量 NN 推理速度 |
| `onnx` | 构造真实模型的输入、调用 ORT 并获取 CPU 输出。`--batch-size` 最大为 256 |
| `onnx-cache` | 封装真实模型的缓存处理。batch size 为 1 |
| `onnx-batch-cache` | 构造输入、查询 batch 缓存并对 miss 项进行批量推理。`--batch-size` 最大为 256 |

在缓存模式下，`cold` 指 warmup 后清空全部缓存条目再遍历 1 次 corpus 的耗时，`measured` 指随后循环遍历 corpus 的耗时，清空缓存的耗时不计入其中。由于 corpus 中的重复输入或 hash 冲突会影响 hit/miss，请不要仅凭阶段名称判断，而应查看 `cold_stats` / `measured_stats` 中的实际请求数、backend 调用次数和 hit 次数。`--cache-mib 0` 用作不启用缓存的对照组。在 scalar 缓存模式下，`--reuse-encoded false` 会停止转发至 encoded API，用于在同一个二进制文件中对比 cache miss 时的旧路径。该选项默认值为 `true`，在禁用缓存或 backend 不支持时不生效。

通用的默认值为 `--iterations 100 --warmup 10 --batch-size 1 --cache-mib 64`。ONNX 模式的默认值为 `--device -1`（CPU）和 `--cuda-tf32 true`，设为 `false` 会禁用 CUDA TF32。ONNX 模式下的 `--threads N` 用于指定 ONNX Runtime 在单个算子内部使用的线程数（`OnnxConfig.intra_threads`，默认值为 1），仅在指定该参数时才会在 JSON 中输出 `threads`。由于 `onnx` / `onnx-batch-cache` 末尾 batch 的大小为 corpus 的剩余条目数，若要按指定的 batch size 进行测量，请确保输入条目数为其整数倍。

`setup_seconds` 为 evaluator / buffer 的构建耗时，`input_seconds` 为等待标准输入与解析 SFEN 的耗时。`onnx-cache` / `onnx-batch-cache` 的模型加载耗时则会单独输出为 `model_setup_seconds`。`measured.seconds` 是包含将推理结果同步返回至 CPU 在内的挂钟时间，并非单纯的 GPU kernel 耗时。JSON 中的 `checksum` 仅用于消费输出，并非衡量模型正确性或棋力的指标。由于结果会受共享机器上的 CPU 争用和 GPU 频率波动影响，请在相同的输入、build profile 和运行条件下重复测量并对比。

`onnx-batch-cache` 会将输入 encode 计入迭代时间，并在计时前预先分配所有可复用的 buffer。即使指定 `--cache-mib 0`，也会走相同的 batch API。`cold_nn_positions` / `measured_nn_positions` 表示实际传递给 backend 的局面数，`batch_allocated_bytes` 表示 wrapper 的额外内存空间，`input_allocated_bytes` 表示调用方的输入内存空间。

`model_probe` 在末尾传入 `encoded` 参数可验证接收借用输入的 scalar API，传入 `encoded-batch` 可验证接收借用输入的 batch API；默认使用原有的 Position batch API。

```bash
cargo build --release -p rshogi-dl --features onnx --example model_probe
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded < positions.sfen
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded-batch < positions.sfen
```

在末尾追加 `basic` 或 `tokens` 可覆盖输入格式，用于验证格式不匹配时的拒绝行为。

### 两种推理配置的输出差异

`model_probe compare` 会使用基准（reference）和目标（candidate）两种配置对标准输入的 SFEN 进行推理，并以单行 JSON 输出两者的差异。该命令用于在调整精度、切换执行设备或重新转换模型时，在统一标准下检验输出差异。

```bash
target/release/examples/model_probe compare \
  --reference-model /path/to/model.onnx --reference-device 0 --reference-precision fp32 \
  --candidate-precision tensorrt-fp16 --tensorrt-cache /path/to/engine-cache \
  --batch-size 16 --max-legal-total-variation 0.01 --max-value-diff 0.005 --max-top-mismatches 0 < positions.sfen
```

| 选项 | 默认值 | 说明 |
|---|---|---|
| `--reference-model` | （必填） | 基准 ONNX 模型 |
| `--reference-device` | -1 | 基准设备。负数表示 CPU，0 及以上表示 CUDA 的 GPU 编号 |
| `--reference-precision` | `fp32` | `fp32`（CPU，或禁用 TF32 的 CUDA）、`tf32`（CUDA 默认配置）、`tensorrt-fp16` |
| `--candidate-model` / `--candidate-device` | 与基准相同 | 目标 ONNX 模型和设备 |
| `--candidate-precision` | `fp32` | 目标精度 |
| `--batch-size` | 16 | 单次推理传入的局面数上限；末尾 batch 的大小为剩余局面数 |
| `--tensorrt-cache` | 无 | `tensorrt-fp16` 的 engine 缓存保存路径 |
| `--max-value-diff` / `--max-legal-total-variation` / `--max-policy-diff` / `--max-top-mismatches` | 无 | 对应指标的上限；若有任一项超出，则以退出码 1 结束 |

| 输出 | 含义 |
|---|---|
| `value_max_abs` / `value_mean_abs` | value 绝对差的最大值与平均值 |
| `legal_total_variation_max` / `legal_total_variation_mean` | 仅对合法着法执行 softmax 后所得概率分布的总变差距离的最大值与平均值 |
| `legal_top_mismatches` | 合法着法中 logit 最大的着法与基准不一致的局面数 |
| `policy_max_abs` | 全部 2187 个 logits 的最大绝对差（包含非法着法的标签） |
| `positions` / `positions_without_legal_moves` | 参与对比的局面数，以及因无合法着法而未计入概率对比的局面数 |
| `passed` / `failures` | 上限校验结果及超出上限的项目 |

由于程序边读取局面边按 batch 进行对比，局面数量没有上限。由于会同时加载两种配置，GPU 内存会占用 2 个模型的用量。当两种配置相同、SFEN 无效或输出中出现非有限值时，程序会报错退出。`tensorrt-fp16` 适用于 token 输入的模型。

`model_probe` 的 `parallel` 模式使用有序并行 iterator API，`values` 模式使用 value-only API。`values` 以 `MAX_BATCH` 为每批大小，最多推理 1024 个局面，输出的 JSON 中 `policy` 为空数组。这些模式不支持覆盖输入格式。

## 预先构建 TensorRT 引擎

`tensorrt_engine` 示例程序支持 token 格式和基本格式的模型，会分别以 1 行和最大 batch 执行推理。程序会将按配置划分目录中的非空 `.engine` 文件打印到标准输出，作为会话可能已生成或复用的候选文件。每行中的 `new` 表示新建，`updated` 表示文件大小或修改时间发生变化，`existing` 表示运行前已存在的候选文件。即使只有已存在的候选文件，也会输出相应说明并视为成功。无法确定单个文件是否实际用于推理。在模型加载完成前，请勿替换模型文件。

```bash
cargo build --release -p rshogi-dl --features onnx --example tensorrt_engine
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/tensorrt_engine /path/to/model.onnx 0 16 /path/to/engine-cache --per-configuration
```

参数顺序为 `MODEL DEVICE MAX_BATCH CACHE_DIR`。前 3 个参数分别传入与 USI 的 `DNN_Model`、`Device`、`DNN_Batch_Size` 相同的值。预先构建时始终启用按配置划分的缓存（`--per-configuration` 可省略）。对局时请在 `TensorRTCacheDir` 中指定相同的 `CACHE_DIR`，并设置 `TensorRTCachePerConfiguration=true`。如果仅替换了外部权重文件，请改用另一个 `CACHE_DIR`。`--cuda-graph` 对应 `TensorRTGraph=true`，`--timing-cache` 对应 `TensorRTTimingCache=true`，`--context-memory-sharing` 对应 `TensorRTContextMemorySharing=true`，`--layer-norm-fp32` 对应 `TensorRTLayerNormFP32=true`。由于配置不同会导致引擎重新构建，请确保参数与对局设置保持一致。如有多块 GPU，请针对每个 `DEVICE` 各执行一次。

加上 `--cuda-graph` 即可同时预先构建常规引擎和行数固定为 `MAX_BATCH` 的 CUDA Graph 专用引擎。专用引擎保存在单独的缓存子目录中，因此首次使用时会重新构建，无法复用此前构建的引擎。

`ModelEvaluator::with_tensorrt_graph` 在基本格式（float / u8）和 token 格式下，会使用专用于最大 batch 的 CUDA Graph 会话。该功能需要 TensorRT、CUDA 12 runtime，以及不小于 2 的 batch 上限。填充后的执行批量小于最大 batch 时，会使用常规的 TensorRT 会话执行。启用 `ModelOptions::pad_to_graph` 后，会复制首个局面以填充至最大 batch，并仅返回实际局面的 policy 和 value。也可以通过 `ModelOptions::min_batch` 指定最小执行批量。同时使用额外的 TensorRT batch profile 与 CUDA Graph 会报错。

如果自行将输入补齐到固定批次大小，请向 `onnx::FixedBatchRunner<T, N>::new` 传入配置、模型选项、输入格式、是否接收 policy 输出以及构建器优化级别（`None` 或 `Some(0)` 至 `Some(5)`）。
基本格式使用 `<f32, 2>` 或未打包的 `<u8, 2>`，token 格式使用 `<i64, 1>` 或 `<u8, 1>`。不接收 policy 输出时，也可以使用仅输出 value 的模型。
`run` 接收补齐到固定批次大小的输入切片数组和实际行数，仅传输和校验实际行的输出，并将这些输出传给回调函数。
请为每种批次大小创建一个会话，在 CUDA Graph 捕获完成前依次串行运行各个会话。建议在负责执行推理的线程上完成捕获，之后不要将 runner 移至其他线程。
固定批次引擎与可变批次引擎分开缓存，按行数和优化级别分别保存。

## policy 输出的校验方式

ONNX policy 输出的有限性校验默认以 64 个元素为一块进行扫描，遇到包含异常值的块时即提前终止。启用 `policy-validation-reduction` feature 后，即使存在异常值，也会扫描全部待校验内容。如需使用，请在构建时指定 `--features onnx,policy-validation-reduction`。

## forward 的阶段诊断

`inference-diagnostics` feature 为 `Evaluator::inference_timings()` 添加了定长且实现 Copy 的累积快照。支持 ORT 后端、ModelEvaluator 和 CachedEvaluator，不支持的评估器返回 None。在未启用该 feature 的构建中，不会编译额外的计时器、计数器及快照 API。

```bash
cargo build --release -p rshogi-dl --features onnx,inference-diagnostics --example benchmark
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --warmup 10 --iterations 100 < positions.sfen
```

`InferenceTimings` 保存自评估器构建以来的 `forward_calls`、`forward_failures`、`positions`，以及按 `InferenceStage` 顺序排列的 7 个阶段的 `calls`、`errors` 和 `nanoseconds`。calls 表示进入该阶段的次数，而非输入绑定时各个 API 的调用次数。positions 也会计入失败的 forward 所处理的局面。各数值在 u64::MAX 处饱和。通过 `checked_since(before)` 可计算同一评估器的快照差值，若计数器出现回退则返回 None。缓存的 clear / reset_stats 不会重置这些累积值。

| 阶段 | 包含的处理 |
|---|---|
| tensor_refs | 构建输入 TensorRef，以及针对 u8 模型的输入转换 |
| binding_setup | 构建输出 MemoryInfo 和 binding |
| input_bind | 全部输入的绑定 |
| output_bind | 全部输出的绑定 |
| run_binding | ORT run_binding 及输出获取封装 |
| output_validation_copy | forward 内的形状与有限性检查及输出拷贝 |
| cleanup | 释放输出、binding、MemoryInfo 和输入 TensorRef |

basic / token 的 Position、value-only、有序并行迭代器、encoded scalar 与 encoded batch 均针对各格式共用的 forward 进行计时。计时不包含输入编码、将 token 转换为 i64、缓存查找、scalar adapter 的额外拷贝以及模型加载。进入 forward 之前的参数错误与空 batch 也不计入统计。forward 内部的 Result 错误会记录失败阶段，以及对截至该时刻已构建资源的 cleanup。拷贝之前的形状与有限性检查保持不变。

benchmark 中的 `inference_timings.warmup` / `cold` / `measured` 分别是原有各阶段前后的快照差值。若全部命中缓存，forward 的增量为 0。不支持的 evaluator 为 null，没有独立 cold 阶段的 `onnx` 模式下 cold 也为 null，不会为了诊断而额外执行 forward。

所有阶段测得的都是可能包含同步与传输的挂钟时间。请勿将 input/output 绑定视为纯粹的 host 端处理时间，也不要将 run_binding 或 ORT 的 Node profile 视为单纯的 GPU kernel 耗时。由于计时器本身也存在开销，请勿将诊断构建与常规构建的耗时直接等同比较。

在 Unix 上，启用了 ONNX feature 的示例程序会在释放推理会话并刷新 stdout/stderr 后退出进程，以规避 ORT 进程全局的退出处理。发生执行错误或刷新失败时，将以非 0 状态码退出。

### 单独测量基本格式的推理

`inference_call` 从无让子的初始局面出发，使用固定种子选择合法着法，准备实际局面的已编码 batch。经过 5 次预热后，重复执行指定次数的 forward，并以 µs 为单位输出各阶段与整次调用的平均值。局面生成与编码仅在测量前执行一次，并单独输出其数值。请通过 `ORT_DYLIB_PATH` 和 `LD_LIBRARY_PATH` 指定 ORT 及 CUDA、TensorRT 库。

```bash
cargo build --release -j 4 -p rshogi-dl --features onnx,inference-diagnostics --example inference_call
target/release/examples/inference_call /path/to/model.onnx /path/to/trt-cache 80 500 --capacity 128
```

将第 2 个参数设为缓存路径时，将在 GPU 0 上使用 TensorRT FP16 和 CUDA EP。`--capacity` 指定最大推理宽度，省略时与执行宽度一致。默认情况下，1 到最大宽度由 1 个 TensorRT 优化配置（optimization profile）处理。例如指定 `--capacity 96 --profiles 16,32,48,64` 时，会划分为 1–16、17–32、33–48、49–64、65–96 行这几个区间，各区间的最优宽度为其上限。模型加载时会为每个区间创建会话，推理时根据输入行数选择匹配的会话。上限须以无重复的升序正整数指定，且全部小于 `--capacity`。在 Rust API 中通过 `OnnxConfig::tensorrt_batch_profiles` 进行配置。此配置仅适用于基本格式的 TensorRT 模型。对于 `TensorRTBatchProfiles` 的每个区间（包括末尾直至最大 batch 的区间），都会为每个推理槽位创建独立的 TensorRT 会话。加载时间与 GPU 内存占用会随区间数 × `InferenceSlots` 相应增加。将第 2 个参数设为 `cpu` 时，将在 CPU 上运行。添加 `--compare /path/to/reference.onnx` 时，会使用相同执行提供程序的单个优化配置加载参考模型，并在 2 组相同宽度的 batch 上输出 value 与 policy 是否按位一致及最大绝对差。默认情况下，按位不一致会被视为错误。如需允许 FP16 kernel 之间的差异，可通过 `--compare-tolerance` 指定最大绝对差的容差值。使用 `--profile /path/to/prefix` 运行时会保存 ORT profile，可用于查看各节点的 EP 分配情况。常规测量与 profile 采集请分两次运行。`--profile` 与 `--profiles` 不能同时使用。

如需比较 u8 格式，请在仓库根目录执行以下命令。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py /path/to/model.onnx /path/to/model-u8.onnx
```

该命令会保留原模型的计算与输出，并将输入替换为 `input1_u8`（`[N,62,9,9]`）和 `input2_u8`（`[N,57,1,1]`）。输入通过 Cast 还原为 f32，持驹与将军的 plane 则通过 Expand 扩展为 9×9。在 TensorRT 中使用时，预期将包含该 Cast/Expand 在内的整个计算图全部交由 TensorRT EP 执行。TensorRT 支持此类预处理。如果计算图被拆分，导致动态形状的中间张量成为 TensorRT EP 的输入，可能会造成会话构建失败。1 个局面的输入大小将从 38,556 B 缩减至 5,079 B，引擎会根据 ONNX 的输入类型选择执行路径。转换要求 ONNX IR 4 及以上版本，以及默认域的 opset 8 及以上版本。

加上 `--packed` 后，二值 plane 会按每个元素 1 bit 打包。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py --packed /path/to/model.onnx /path/to/model-packed.onnx
```

输入变为 uint8 的 `input1_packed`（`[N,628]`，盘面 62 个 plane 按 plane、格子的顺序从低位开始打包）和 `input2_packed`（`[N,8]`，持驹与将军的 57 个 plane 每个 plane 1 bit），1 个局面 636 B。计算图开头用 Cast、Mul、Floor、Sub、Reshape、Slice、Expand 还原为 f32 的 plane，因此原模型的计算使用相同的输入值。不使用 BitShift。转换条件与 u8 格式相同。
