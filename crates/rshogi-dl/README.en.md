<!-- i18n-source: c6c4c09e5a5fd5ae65e719b6898c186faa1ddf71 -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-dl

A shared library for shogi policy/value inference. Inputs in the basic format are `input1 [B,62,9,9]` (piece placement, attacks, and attack counts for each side) and `input2 [B,57,9,9]` (pieces in hand for each side and check status). Both place the side to move's features first. The outputs are 2187 policy logits and the win probability for the side to move. Each policy logit is indexed by the destination square together with either the move direction and promotion status or the type of piece being dropped. It can load dlshogi-distributed ONNX models in this format. Models in other formats that include entering-king features are not accepted.

`Evaluator` performs inference on a single board state only. Applying softmax over legal moves, game-end detection from move history, and search statistics are the caller's responsibility. NNUE evaluation files are not supported.

`cache::CachedEvaluator` is a fixed-capacity wrapper that retains all elements of the declared input format and raw outputs. It uses the bit sequence of all planes for the basic format and all 96 bytes for the token format as the key, and verifies the full input even on hash collisions. At 0 MiB, it skips input construction and delegates directly. Construct it together with the evaluator that owns the model and provider, and recreate the entire wrapper when replacing them. It does not store history-dependent terminal values or search statistics. Use it only with a backend that depends solely on the declared input and returns the same output for the same input.

Passing `PolicyStorage::LegalMoves` to `CachedEvaluator::with_storage` / `with_batch_capacity_and_storage` stores only the legal move labels, logits, and value per entry. Full-input matching works the same way, and a hit occurs only when the sequence of legal moves also matches. Variable-length entries are placed in a circular region in write order, overwriting the oldest entries first. This storage mode is reused only by `Evaluator::evaluate_legal` / `evaluate_encoded_batch_legal` (APIs where the caller passes legal move labels and reads only the logits at those positions). `evaluate` / `evaluate_encoded_batch`, which return full outputs, delegate to the backend. With the default `PolicyStorage::FullPolicy`, the legal-move APIs also reuse the full-output cache directly.

Basic batch inputs retain the full key for each row and overwrite only the features that changed upon reuse. The same key is shared for cache lookups and insertions.

`InputBuffer::encode` creates the full input for a position and returns a read-only `EncodedInput`.
For backends that support `Evaluator::evaluate_encoded`, the input from a cache miss is used for inference without rebuilding it.
Unsupported backends return `None` without modifying the output, and the cache passes the same original position to the legacy `evaluate`.
Format mismatches and inference failures return an error and are not retried with the legacy API. Finish using the view before re-encoding the buffer.
On `CachedEvaluator` itself, `evaluate_encoded` returns `None` as unsupported. Because forwarding directly to the backend would bypass cache lookups and statistics, callers using the cache should pass positions to `evaluate`.

`ModelEvaluator::evaluate_values` splits positions into chunks of at most the maximum batch size and returns only the expected score for the side to move.
`evaluate_with_policy_iter` takes an `IndexedParallelIterator<Item = &Position>` and appends the value and policy for up to the maximum batch size of
positions in input order. The existing slice-based `evaluate_with_policy` is also available.
The parallel iterator encodes without allocating intermediate arrays of positions or references. The returned values are probabilities; conversion to cp is performed by the caller.

`InputBatchBuffer::new(format, capacity)` allocates a flat input array of the same format once. Encode positions with `push` or append existing full inputs with `push_encoded`, and pass the `EncodedBatch` from `view()` to `evaluate_encoded_batch`. Prepare one value element per position and positions × 2187 policy elements. An empty batch is accepted with empty outputs. Finish using the view before mutating the buffer.

Check support for batch inference with `encoded_batch_capacity()`. Declaring `input_format()` alone does not imply batch support. The ORT backend supports up to the configured maximum batch size, and verifies the shape and finiteness of all outputs before copying them to the output buffers. Mismatches in format, capacity, or output length as well as inference failures return an error without modifying the caller's outputs.

Prepare cached batch calls with `CachedEvaluator::with_batch_capacity(inner, cache_mib, capacity)`. Even when `cache_mib = 0`, the backend must declare its input format and batch support. All inputs are checked, and only misses are combined into a single backend call. Duplicate misses are not deduplicated. All miss outputs are validated before being inserted into the cache in request order; on failure, both the cache and the caller's outputs are preserved. `new()` does not allocate batch storage and uses the existing scalar API.

`CachedEvaluator::allocated_bytes()` is the region counted toward the scalar cache's MiB budget. Additional full-output staging, miss inputs, keys, and indices can be checked separately with `CachedEvaluator::batch_allocated_bytes()`. Caller-owned input memory can be checked with `InputBatchBuffer::allocated_bytes()` and is not included in these wrapper counts. `CacheStats.requests` and `hits` are position counts, and `nn_calls` is the actual number of backend calls. In batch mode, `requests = hits + nn_calls` does not hold. `nn_positions()` is the number of positions passed to the backend, including failed calls. `reset_stats()` and `clear()` reset all of these. On failure, `requests` includes the attempted positions that passed validation, while `hits` counts only positions returned successfully.

With a batch workspace or inference slots, `batch_row_histogram()` yields pairs of input row count before padding and call count in ascending row order. It skips zero counts. The sum of rows times calls equals `nn_positions()`.

Default features do not depend on a GPU or ONNX Runtime. The `onnx` feature enables the ORT backend. Point `ORT_DYLIB_PATH` to a shared library compatible with ONNX Runtime API 24. A non-negative device in `OnnxConfig` uses CUDA, and a negative one uses CPU. Setting `gpu_provider` to `GpuProvider::DirectMl` executes non-negative devices on Windows via DirectML. TensorRT must be selected explicitly, and the engine cache should be stored in a location corresponding to the model and execution environment being used.

Specifying `--features onnx,cuda-pinned-output` uses pinned host memory for the CUDA EP policy and value outputs. It is disabled by default. CPU and TensorRT use regular host memory.

Specifying `--features onnx,cuda-basic-single-row-session` routes single-position calls to a dedicated session for CUDA inference with basic plane inputs. This applies to configurations with a maximum batch size of 2 or greater. Because the model is loaded a second time during initialization, it affects startup time and memory usage. Configurations with ORT profiling enabled use a single session.

Input names, shapes, and dtypes as well as output shapes are validated, requiring finite values in `[0,1]` for value and finite logits for policy. Use a model where sigmoid has already been applied to value. Because a model's semantics cannot be determined from shapes alone, also check the specification from the source where it was obtained.

Features, all legal move labels, and inference outputs for each SFEN can be exported as JSONL.

```bash
cargo build --release -p rshogi-dl --features onnx --example evaluate
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/evaluate /path/to/model.onnx 0 < positions.sfen
```

Model distribution is not included. Check each distribution source for the terms of obtaining, using, and redistributing models.

## Finite-Iteration Performance Measurement

The `benchmark` example outputs separate timings as JSON for loading SFENs, building the evaluator, warmup, and iterative execution. Standard input accepts up to 1024 lines of 4096 bytes each; if empty, the starting position is used. Input parsing is excluded from iteration time. `--iterations` specifies how many times to iterate over the entire corpus, and `--warmup` specifies how many passes to run before measurement. Each phase supports up to 10 million requests.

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

| mode | What is measured |
|---|---|
| `encode-basic` / `encode-tokens` | Basic feature / token creation only |
| `cache-basic` / `cache-tokens` | Cache processing using a cheap, deterministic synthetic evaluator; does not measure NN inference speed |
| `onnx` | Input preparation, ORT invocation, and CPU output retrieval for a real model. `--batch-size` is up to 256 |
| `onnx-cache` | Cache processing wrapping a real model. Batch size is 1 |
| `onnx-batch-cache` | Input preparation, batch cache lookup, and batched inference for misses. `--batch-size` is up to 256 |

In cache mode, `cold` is the time to run through the corpus once after clearing all entries following warmup, and `measured` is the time to iterate over the corpus immediately afterward. Cache-clearing time is excluded. Because duplicate inputs in the corpus or hash collisions affect hit/miss counts, do not judge solely by the phase name—check the actual request count, backend call count, and hit count in `cold_stats` / `measured_stats`. `--cache-mib 0` serves as a baseline without a cache. In scalar cache mode, `--reuse-encoded false` disables forwarding to the encoded API so you can compare against the legacy cache-miss path using the same binary. The default is `true`, and it has no effect when caching is disabled or on unsupported backends.

The common default values are `--iterations 100 --warmup 10 --batch-size 1 --cache-mib 64`. In ONNX mode, the defaults are `--device -1` (CPU) and `--cuda-tf32 true`, where `false` disables CUDA TF32. `--threads N` in ONNX mode sets the number of threads ONNX Runtime uses within a single operator (`OnnxConfig.intra_threads`, default 1) and emits `threads` in the JSON output only when specified. Because the trailing batch in `onnx` / `onnx-batch-cache` contains the remaining entries in the corpus, make the number of input entries a multiple of the specified batch size when measuring at that batch size.

`setup_seconds` is the evaluator / buffer construction time, and `input_seconds` is the time spent waiting on standard input and parsing SFENs. For `onnx-cache` / `onnx-batch-cache`, model loading time is reported separately as `model_setup_seconds`. `measured.seconds` is wall-clock time including waiting until synchronized inference results are returned to the CPU, not GPU kernel time alone. The JSON `checksum` exists to consume the output and does not validate model correctness or playing strength. Because results include CPU contention on shared machines and GPU clock fluctuations, compare by running repeated measurements with the same inputs, build profile, and runtime conditions.

`onnx-batch-cache` includes input encoding in the iteration time and allocates all reusable buffers before timing begins. Even with `--cache-mib 0`, it goes through the same batch API. `cold_nn_positions` / `measured_nn_positions` record the number of positions actually passed to the backend, `batch_allocated_bytes` is the additional space allocated by the wrapper, and `input_allocated_bytes` is the caller's input buffer space.

`model_probe` can verify the borrowed-input scalar API by passing `encoded` as the final argument, or the borrowed-input batch API with `encoded-batch`. The original Position batch API is the default.

```bash
cargo build --release -p rshogi-dl --features onnx --example model_probe
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded < positions.sfen
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded-batch < positions.sfen
```

Appending `basic` or `tokens` at the end overrides the input format so you can also verify rejection of format mismatches.

### Output Differences Between Two Inference Configurations

`model_probe compare` runs inference on SFENs from standard input using two configurations—a reference and a candidate—and outputs the differences as a single line of JSON. It is intended for checking differences on a common scale when changing precision or execution device, or after re-converting a model.

```bash
target/release/examples/model_probe compare \
  --reference-model /path/to/model.onnx --reference-device 0 --reference-precision fp32 \
  --candidate-precision tensorrt-fp16 --tensorrt-cache /path/to/engine-cache \
  --batch-size 16 --max-legal-total-variation 0.01 --max-value-diff 0.005 --max-top-mismatches 0 < positions.sfen
```

| Option | Default | Description |
|---|---|---|
| `--reference-model` | (required) | Reference ONNX model |
| `--reference-device` | -1 | Reference device. Negative for CPU; 0 or greater for a CUDA GPU index |
| `--reference-precision` | `fp32` | `fp32` (CPU, or CUDA with TF32 disabled), `tf32` (CUDA default), `tensorrt-fp16` |
| `--candidate-model` / `--candidate-device` | Same as reference | Candidate ONNX model and device |
| `--candidate-precision` | `fp32` | Candidate precision |
| `--batch-size` | 16 | Maximum number of positions per inference call. The trailing batch uses the remaining positions |
| `--tensorrt-cache` | None | Directory to store the `tensorrt-fp16` engine cache |
| `--max-value-diff` / `--max-legal-total-variation` / `--max-policy-diff` / `--max-top-mismatches` | None | Upper bound for the corresponding metric. Exits with code 1 if any threshold is exceeded |

| Output | Meaning |
|---|---|
| `value_max_abs` / `value_mean_abs` | Maximum and mean absolute difference of value |
| `legal_total_variation_max` / `legal_total_variation_mean` | Maximum and mean total variation distance of softmax probabilities over legal moves only |
| `legal_top_mismatches` | Number of positions where the legal move with the highest logit differs from the reference |
| `policy_max_abs` | Maximum absolute difference across all 2187 logits (including labels for illegal moves) |
| `positions` / `positions_without_legal_moves` | Number of compared positions, and number of positions excluded from probability comparison due to having no legal moves |
| `passed` / `failures` | Threshold pass/fail result and the items that exceeded their limits |

Positions are read and compared batch by batch, so there is no upper limit on the number of positions. Because both configurations are loaded simultaneously, GPU memory for two models is used. The command exits with an error if the two configurations are identical, if an SFEN is invalid, or if any output contains a non-finite value. `tensorrt-fp16` is supported for token-input models.

In `model_probe`, `parallel` uses the ordered parallel iterator API, and `values` uses the value-only API. `values` runs inference on up to 1024 positions in chunks of `MAX_BATCH`, leaving `policy` as an empty array in the JSON output. Input format overrides cannot be specified for these modes.

## Pre-Building TensorRT Engines

The `tensorrt_engine` example runs inference for a single row and for the maximum batch size on both token-format and basic-format models. It prints non-empty `.engine` files in the per-configuration directory to standard output as candidates that the session may have created or reused. On each line, `new` indicates a newly created file, `updated` indicates a change in size or modification timestamp, and `existing` indicates a candidate that was already present before execution. Even if only existing candidates are found, it prints a message to that effect and succeeds. It cannot determine whether any individual file was actually used for inference. Do not replace the model file until model loading has completed.

```bash
cargo build --release -p rshogi-dl --features onnx --example tensorrt_engine
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/tensorrt_engine /path/to/model.onnx 0 16 /path/to/engine-cache --per-configuration
```

The arguments are in the order `MODEL DEVICE MAX_BATCH CACHE_DIR`. Pass the same values as the USI options `DNN_Model`, `Device`, and `DNN_Batch_Size` for the first three arguments. Pre-building always uses the per-configuration cache (`--per-configuration` is optional). During games, set `TensorRTCacheDir` to the same `CACHE_DIR` and set `TensorRTCachePerConfiguration=true`. Use a different `CACHE_DIR` if you replace only external weight files. `--cuda-graph` corresponds to `TensorRTGraph=true`, `--timing-cache` to `TensorRTTimingCache=true`, `--context-memory-sharing` to `TensorRTContextMemorySharing=true`, and `--layer-norm-fp32` to `TensorRTLayerNormFP32=true`. Because engines are rebuilt whenever settings differ, match the configuration used during games. If you have multiple GPUs, run this once for each `DEVICE`.

Pass `--cuda-graph` to prebuild both the regular engine and a dedicated CUDA Graph engine with exactly `MAX_BATCH` rows. The dedicated engine uses a separate cache subdirectory, so it is rebuilt on first use even if you previously cached an engine.

`ModelEvaluator::with_tensorrt_graph` uses a CUDA Graph session dedicated to the maximum batch size for both basic format (float / u8) and token format. It requires TensorRT, the CUDA 12 runtime, and a maximum batch size of 2 or greater. When the effective batch width after padding is smaller than the maximum batch size, execution falls back to a regular TensorRT session. Enabling `ModelOptions::pad_to_graph` duplicates the first position to pad up to the maximum batch size and returns only the policy and value for the actual positions. `ModelOptions::min_batch` can also be used to specify the minimum execution width. Combining additional TensorRT batch profiles with CUDA Graph results in an error.

If you pad inputs to a fixed batch size yourself, pass the configuration, model options, input format, whether to return policy outputs, and the builder optimization level (`None` or `Some(0)` through `Some(5)`) to `onnx::FixedBatchRunner<T, N>::new`.
Use `<f32, 2>` or unpacked `<u8, 2>` for the basic format and `<i64, 1>` or `<u8, 1>` for the token format. If you do not request policy outputs, you can also use a value-only model.
`run` takes an array of input slices padded to the fixed batch size and the actual row count. It transfers, validates, and passes only the outputs for real rows to the callback.
Create a session for each batch size and run the sessions one at a time until CUDA Graph capture is complete. We recommend completing capture on the thread that will run inference and keeping the runner on that thread afterward.
The cache stores fixed-batch engines separately from variable-batch engines, grouped by row count and optimization level.

## Policy Output Validation Mode

By default, finiteness validation of ONNX policy outputs scans 64 elements at a time and stops at the first block containing an invalid value. Enabling the `policy-validation-reduction` feature scans the entire validation target even when an invalid value is present. To use it, specify `--features onnx,policy-validation-reduction` at build time.

## forward Stage Diagnostics

The `inference-diagnostics` feature adds a fixed-size, Copy cumulative snapshot to `Evaluator::inference_timings()`. It supports the ORT backend, ModelEvaluator, and CachedEvaluator; unsupported evaluators return None. In builds without this feature, the additional timers, counters, and snapshot API are not compiled.

```bash
cargo build --release -p rshogi-dl --features onnx,inference-diagnostics --example benchmark
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --warmup 10 --iterations 100 < positions.sfen
```

`InferenceTimings` holds `forward_calls`, `forward_failures`, and `positions` since evaluator construction, along with `calls`, `errors`, and `nanoseconds` for the 7 stages in `InferenceStage` order. calls counts the number of times a stage was entered, not individual API calls for input binding. positions also includes positions from failed forward calls. Each value saturates at u64::MAX. `checked_since(before)` computes the snapshot diff for the same evaluator and returns None if any counter has gone backward. Cache clear / reset_stats do not reset these cumulative values.

| Stage | Operations Included |
|---|---|
| tensor_refs | Construction of input TensorRefs and input conversion for u8 models |
| binding_setup | Construction of output MemoryInfo and bindings |
| input_bind | Binding of all inputs |
| output_bind | Binding of all outputs |
| run_binding | ORT run_binding and output retrieval wrapper |
| output_validation_copy | Shape and finiteness checks and output copy inside forward |
| cleanup | Release of outputs, bindings, MemoryInfo, and input TensorRefs |

basic / token Position, value-only, ordered parallel iterator, encoded scalar, and encoded batch paths all measure the same per-format forward call. Input encoding, conversion of tokens to i64, cache lookup, additional copies in the scalar adapter, and model loading are excluded. Argument errors before entering forward and empty batches are also not counted. Result errors inside forward record the failed stage and the cleanup of resources constructed up to that point. Shape and finiteness checks before copying are preserved.

In benchmark, `inference_timings.warmup` / `cold` / `measured` are the snapshot diffs taken before and after each existing phase. If there are only cache hits, the forward increment is 0. Unsupported evaluators output null, and cold in `onnx` mode (which has no separate cold phase) is also null; no extra forward calls are executed for diagnostics.

All stages measure wall-clock time that may include synchronization and data transfers. Do not treat input/output bind as pure host processing time, and do not treat run_binding or ORT's Node profile as GPU kernel time alone. Because the timers themselves incur overhead, do not compare timings from a diagnostics build directly against those from a regular build.

On Unix, examples built with the ONNX feature enabled exit the process after releasing the inference session and flushing stdout/stderr, avoiding ORT's process-global teardown. Execution errors and flush failures exit with a non-zero status.

### Measuring Basic-Format Inference in Isolation

`inference_call` selects legal moves with a fixed seed from the standard starting position to prepare an encoded batch of real positions. After 5 warmup iterations, it repeats forward for the specified number of iterations and outputs the mean time in µs for each stage and for the overall call. Position generation and encoding are performed once before measurement and reported separately. Specify the ORT, CUDA, and TensorRT libraries via `ORT_DYLIB_PATH` and `LD_LIBRARY_PATH`.

```bash
cargo build --release -j 4 -p rshogi-dl --features onnx,inference-diagnostics --example inference_call
target/release/examples/inference_call /path/to/model.onnx /path/to/trt-cache 80 500 --capacity 128
```

Passing a cache directory as the second argument runs TensorRT FP16 and CUDA EP on GPU 0. `--capacity` specifies the maximum inference batch size and defaults to the run batch size when omitted. By default, sizes from 1 up to the maximum batch size are handled by a single TensorRT optimization profile. With `--capacity 96 --profiles 16,32,48,64`, the sizes are split into ranges of 1–16, 17–32, 33–48, 49–64, and 65–96 rows, with each range's optimal size set to its upper bound. A session is created per range when loading the model, and the session matching the number of input rows is selected at inference time. Specify the upper bounds as positive integers in ascending order without duplicates, all less than `--capacity`. In the Rust API, configure `OnnxConfig::tensorrt_batch_profiles`. This setting is exclusively for basic-format TensorRT models. For each range in `TensorRTBatchProfiles` (including the final range up to the maximum batch size), a separate TensorRT session is created per inference slot. Model load time and GPU memory usage scale with the number of ranges × `InferenceSlots`. Passing `cpu` as the second argument runs on CPU. Adding `--compare /path/to/reference.onnx` loads the reference model with a single profile on the same execution provider and reports bit-exactness and maximum absolute difference for value and policy across 2 same-size batches. By default, any bit mismatch is treated as an error. To allow differences between FP16 kernels, pass the maximum absolute difference tolerance to `--compare-tolerance`. Running with `--profile /path/to/prefix` saves an ORT profile so you can inspect per-node EP placement. Keep regular benchmarking and profile capture in separate runs. `--profile` and `--profiles` cannot be used together.

To compare the u8 format, run the following from the repository root:

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py /path/to/model.onnx /path/to/model-u8.onnx
```

This preserves the original model's computation and outputs while replacing the inputs with `input1_u8` (`[N,62,9,9]`) and `input2_u8` (`[N,57,1,1]`). Cast converts them back to f32, and Expand broadcasts the pieces-in-hand and check planes to 9×9. When used with TensorRT, the entire graph including this Cast/Expand preprocessing is intended to run on TensorRT EP. TensorRT supports this preprocessing. If the graph is partitioned and a dynamically shaped intermediate tensor becomes an input to TensorRT EP, session creation may fail. The input size per position drops from 38,556 B to 5,079 B, and the engine selects the execution path based on the ONNX input types. Conversion requires ONNX IR 4 or higher and default-domain opset 8 or higher.

With `--packed`, the binary planes are packed into one bit per element.

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py --packed /path/to/model.onnx /path/to/model-packed.onnx
```

The inputs become uint8 `input1_packed` (`[N,628]`, the 62 board planes packed in plane-then-square order from the least significant bit) and `input2_packed` (`[N,8]`, the 57 pieces-in-hand and check planes at one bit per plane), 636 B per position. The head of the graph restores the f32 planes with Cast, Mul, Floor, Sub, Reshape, Slice, and Expand, so the original computation sees the same input values. BitShift is not used. The conversion requirements are the same as for the u8 format.
