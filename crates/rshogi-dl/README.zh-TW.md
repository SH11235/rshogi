<!-- i18n-source: c6c4c09e5a5fd5ae65e719b6898c186faa1ddf71 -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi-dl

這是一個共用的將棋 policy/value 推論函式庫。基本格式的輸入為 `input1 [B,62,9,9]`（各方棋子的配置、攻擊範圍與攻擊數）與 `input2 [B,57,9,9]`（各方的持駒與是否被將軍）。兩者都會將輪到哪一方的特徵排在前面。輸出為結合移動方向、升變、打入與目標格的 2187 個 policy logits，以及輪到哪一方的獲勝機率。可載入採用此格式的 dlshogi 發布 ONNX 模型。不接受包含入玉特徵的其他格式模型。

`Evaluator` 僅就棋盤局面本身執行推論。對合法棋步套用 softmax、依棋步歷史進行終局判定，以及搜尋統計皆由呼叫端負責。不支援 NNUE 的評估檔案。

`cache::CachedEvaluator` 是固定容量的 wrapper，會保存所宣告輸入格式的所有元素與原始輸出。基本格式以所有 plane 的 bit 序列作為鍵值，token 格式則以全部 96 byte 作為鍵值；即使 hash 發生碰撞，仍會比對完整輸入。若容量為 0 MiB，則略過建立輸入並直接委派執行。須與持有模型及 provider 的 evaluator 一同建構，替換時則連同 wrapper 一併重建。不會儲存依賴歷史的終局值或搜尋統計。請將其搭配僅依賴所宣告輸入，且對相同輸入會回傳相同輸出的 backend 使用。

若將 `PolicyStorage::LegalMoves` 傳入 `CachedEvaluator::with_storage` / `with_batch_capacity_and_storage`，每筆資料僅會儲存合法棋步的 label、logit 與 value。完整輸入的比對方式相同，且只有在合法棋步的排列順序也一致時才會判定為 hit。可變長度的項目會依寫入順序存入環狀區域，並從最舊的項目開始覆寫。此儲存方式僅會在 `Evaluator::evaluate_legal` / `evaluate_encoded_batch_legal`（由呼叫端傳入合法棋步的 label，並僅讀取對應位置 logit 的 API）中重複使用。回傳完整輸出的 `evaluate` / `evaluate_encoded_batch` 會直接委派給 backend。在預設的 `PolicyStorage::FullPolicy` 下，合法棋步的 API 也會直接使用完整輸出的快取。

basic 的 batch 輸入會保留每列的完整鍵值，重複使用時僅更新有變動的特徵。相同的鍵值會共用在快取的查詢與登錄中。

`InputBuffer::encode` 會建立局面的完整輸入，並回傳唯讀的 `EncodedInput`。
在支援 `Evaluator::evaluate_encoded` 的 backend 中，發生 cache miss 時不會重新建立輸入，而是直接將其用於推論。
不支援的 backend 不會修改輸出，而是回傳 `None`，快取則會將原本用於 encode 的同一局面傳給舊版 `evaluate`。
格式不符或推論失敗時會回傳錯誤，且不會改用舊版 API 重試。對 buffer 重新 encode 之前，請先結束使用 view。
`CachedEvaluator` 本身的 `evaluate_encoded` 會回傳表示不支援的 `None`。由於直接轉發至 backend 會繞過 cache 比對與統計，使用 cache 的呼叫端請將局面傳給 `evaluate`。

`ModelEvaluator::evaluate_values` 會將局面依最大 batch 分批處理，並只回傳輪到哪一方的期望分數。
`evaluate_with_policy_iter` 接收 `IndexedParallelIterator<Item = &Position>`，並依輸入順序將不超過最大 batch
個局面的 value 與 policy 附加至結果中。亦可使用既有的 slice 形式 `evaluate_with_policy`。
平行 iterator 不會建立局面或參照的中間陣列，而是直接進行 encode。回傳值為機率，轉換為 cp 由呼叫端負責。

`InputBatchBuffer::new(format, capacity)` 會一次配置相同格式的扁平輸入陣列。透過 `push` 將局面 encode，或透過 `push_encoded` 加入既有的完整輸入，再將 `view()` 回傳的 `EncodedBatch` 傳入 `evaluate_encoded_batch`。請準備與局面數相等的 value 元素，以及局面數 × 2187 個 policy 元素。空的 batch 搭配空輸出會正常受理。修改 buffer 之前，請先結束使用 view。

是否支援 batch 推論，請透過 `encoded_batch_capacity()` 確認。僅宣告 `input_format()` 並不代表支援 batch。ORT backend 最高支援至所設定的最大 batch size，並會在確認所有輸出的 shape 與有限性後，才複製到輸出中。若發生格式、容量、輸出長度不符或推論失敗，皆會回傳錯誤，且不會修改呼叫端的輸出。

使用 cache 的 batch 呼叫可透過 `CachedEvaluator::with_batch_capacity(inner, cache_mib, capacity)` 進行準備。即使 `cache_mib = 0`，仍要求 backend 宣告輸入格式與支援 batch。系統會比對所有輸入，僅將 miss 的項目彙整為單次 backend 呼叫，且不會去除重複的 miss。所有 miss 的輸出皆通過驗證後，才會依請求順序寫入 cache；若失敗，則會維持原有的 cache 與呼叫端的輸出不變。`new()` 不會配置 batch 區域，而是使用原有的 scalar API。

`CachedEvaluator::allocated_bytes()` 為計入 scalar cache MiB 預算的區域。額外的完整輸出 staging、miss 輸入、鍵值與索引，可另外透過 `CachedEvaluator::batch_allocated_bytes()` 確認。呼叫端持有的輸入區域可透過 `InputBatchBuffer::allocated_bytes()` 確認，不包含在這些 wrapper 的計數中。`CacheStats.requests` 與 `hits` 為局面數，`nn_calls` 則為實際的 backend 呼叫次數。在 batch 模式下，`requests = hits + nn_calls` 並不成立。`nn_positions()` 為傳給 backend 的局面數，失敗的呼叫也會計入。`reset_stats()` 與 `clear()` 會將上述所有項目重設。發生失敗時，`requests` 會計入通過驗證的嘗試局面數，而 `hits` 僅計入正常回傳的局面。

使用批次工作區或推論插槽時，`batch_row_histogram()` 依列數遞增傳回填補前的列數與呼叫次數，省略次數為零的項目。各列數與呼叫次數的乘積總和等於 `nn_positions()`。

預設 feature 不依賴 GPU 或 ONNX Runtime。啟用 `onnx` feature 即可使用 ORT backend。請在 `ORT_DYLIB_PATH` 指定相容於 ONNX Runtime API 24 的共用函式庫。若 `OnnxConfig` 的 device 為非負數則使用 CUDA，為負數則使用 CPU。若將 `gpu_provider` 設為 `GpuProvider::DirectMl`，非負數的 device 會在 Windows 上透過 DirectML 執行。TensorRT 須明確選取，並請將 engine cache 儲存於對應所使用模型與執行環境的位置。

指定 `--features onnx,cuda-pinned-output` 時，CUDA EP 的 policy 與 value 輸出會使用 pinned host memory。預設為停用。CPU 與 TensorRT 則使用一般的主機記憶體。

指定 `--features onnx,cuda-basic-single-row-session` 時，在基本 plane 輸入的 CUDA 推論中，會將 1 個局面的呼叫獨立分派至專用的工作階段。適用於最大批次大小為 2 以上的組態。由於初始化時會再次載入模型，將影響啟動時間與記憶體使用量。啟用 ORT 效能分析的組態則會使用單一工作階段。

系統會驗證輸入名稱、shape、dtype 與輸出 shape，並要求 value 為 `[0,1]` 範圍內的有限值，policy 為有限的 logits。請使用已對 value 套用 sigmoid 的模型。由於無法單憑 shape 判斷模型的語意，請同時確認取得來源的規格。

可將每個 SFEN 的特徵、所有合法棋步標籤與推論輸出以 JSONL 格式匯出。

```bash
cargo build --release -p rshogi-dl --features onnx --example evaluate
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/evaluate /path/to/model.onnx 0 < positions.sfen
```

本專案不包含模型散布。模型的取得、使用與再散布條件，請向各發布來源確認。

## 有限次數的效能量測

`benchmark` example 會將讀取 SFEN、建構 evaluator、warmup 與反覆執行的時間分開輸出為 JSON。標準輸入最多 1024 行、每行最多 4096 bytes，若為空則使用初始局面。輸入解析不計入反覆執行時間。`--iterations` 為執行整個 corpus 的次數，`--warmup` 為量測前先執行的次數。各區段的請求數上限為 1000 萬。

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

| mode | 量測對象 |
|---|---|
| `encode-basic` / `encode-tokens` | 僅建立基本特徵 / token |
| `cache-basic` / `cache-tokens` | 使用低成本且具決定性的合成 evaluator 進行快取處理，並非 NN 推論速度 |
| `onnx` | 建立實際模型的輸入、呼叫 ORT、取得 CPU 輸出。`--batch-size` 上限為 256 |
| `onnx-cache` | 封裝實際模型的快取處理。batch size 為 1 |
| `onnx-batch-cache` | 建立輸入、比對 batch cache、對 miss 進行批次推論。`--batch-size` 上限為 256 |

cache 模式的 `cold` 是在 warmup 後清除所有 entry，再執行 1 次 corpus 的時間，`measured` 則是緊接著反覆執行 corpus 的時間。清除時間不計入其中。由於 corpus 內的相同輸入或 hash 碰撞會影響 hit/miss，請勿僅憑區段名稱判斷，而應確認 `cold_stats` / `measured_stats` 中的實際請求數、backend 呼叫次數與 hit 次數。`--cache-mib 0` 為不使用快取的對照組。scalar cache 模式的 `--reuse-encoded false` 會停用對 encoded API 的轉發，以便在同一個二進位檔中與 cache miss 的舊路徑比較。預設值為 `true`，在停用快取或不支援的 backend 上沒有效果。

共用預設值為 `--iterations 100 --warmup 10 --batch-size 1 --cache-mib 64`。ONNX 模式的預設值為 `--device -1` (CPU)、`--cuda-tf32 true`，設為 `false` 則會停用 CUDA TF32。ONNX 模式的 `--threads N` 指定 ONNX Runtime 在單一運算中使用的執行緒數（`OnnxConfig.intra_threads`，預設為 1），僅在有指定時才會於 JSON 中輸出 `threads`。由於 `onnx` / `onnx-batch-cache` 的最後一個 batch 僅包含 corpus 剩餘的筆數，若要以指定的 batch size 進行量測，請將輸入筆數設為該值的倍數。

`setup_seconds` 是 evaluator / buffer 的建構時間，`input_seconds` 是等待標準輸入與解析 SFEN 的時間。`onnx-cache` / `onnx-batch-cache` 的模型載入時間會另外以 `model_setup_seconds` 輸出。`measured.seconds` 是包含同步後的推論結果回傳至 CPU 為止的實際經過時間，並非單純的 GPU kernel 執行時間。JSON 中的 `checksum` 是用來確保輸出確實被消耗的數值，並非用來判定模型正確性或棋力的數值。由於會受到共用機器的 CPU 競爭與 GPU 時脈波動影響，請在相同的輸入、build profile 與執行條件下反覆量測並比較。

`onnx-batch-cache` 會將輸入 encode 計入反覆執行時間，並在開始計時前先配置所有重複使用的 buffer。即使設定 `--cache-mib 0`，仍會經過相同的 batch API。`cold_nn_positions` / `measured_nn_positions` 為實際傳給 backend 的局面數，`batch_allocated_bytes` 為 wrapper 額外配置的空間，`input_allocated_bytes` 為呼叫端的輸入空間。

`model_probe` 可在最後加上 `encoded` 參數來驗證借用輸入的 scalar API，加上 `encoded-batch` 則可驗證借用輸入的 batch API。預設使用原本的 Position batch API。

```bash
cargo build --release -p rshogi-dl --features onnx --example model_probe
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded < positions.sfen
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded-batch < positions.sfen
```

在最後加上 `basic` 或 `tokens`，即可覆寫輸入格式並確認格式不一致時的拒絕行為。

### 2 種推論設定的輸出差異

`model_probe compare` 會以基準 (reference) 與比較對象 (candidate) 這 2 種設定，對標準輸入的 SFEN 進行推論，並將輸出差異以單行 JSON 輸出。可用於變更精度、執行目標或重新轉換模型時，以相同的標準確認差異。

```bash
target/release/examples/model_probe compare \
  --reference-model /path/to/model.onnx --reference-device 0 --reference-precision fp32 \
  --candidate-precision tensorrt-fp16 --tensorrt-cache /path/to/engine-cache \
  --batch-size 16 --max-legal-total-variation 0.01 --max-value-diff 0.005 --max-top-mismatches 0 < positions.sfen
```

| 選項 | 預設值 | 說明 |
|---|---|---|
| `--reference-model` | (必填) | 基準 ONNX |
| `--reference-device` | -1 | 基準 device。負數為 CPU，0 以上為 CUDA 的 GPU 編號 |
| `--reference-precision` | `fp32` | `fp32` (CPU，或停用 TF32 的 CUDA)、`tf32` (CUDA 的預設設定)、`tensorrt-fp16` |
| `--candidate-model` / `--candidate-device` | 與基準相同 | 比較對象的 ONNX 與 device |
| `--candidate-precision` | `fp32` | 比較對象的精度 |
| `--batch-size` | 16 | 單次推論傳入的局面數上限。最後一個 batch 為剩餘的局面數 |
| `--tensorrt-cache` | 無 | `tensorrt-fp16` 的 engine cache 儲存位置 |
| `--max-value-diff` / `--max-legal-total-variation` / `--max-policy-diff` / `--max-top-mismatches` | 無 | 對應數值的上限。若有項目超過上限，則以結束碼 1 結束 |

| 輸出 | 意義 |
|---|---|
| `value_max_abs` / `value_mean_abs` | value 絕對差的最大值與平均值 |
| `legal_total_variation_max` / `legal_total_variation_mean` | 僅對合法棋步套用 softmax 後，其機率的總變差距離最大值與平均值 |
| `legal_top_mismatches` | 合法棋步中 logit 最大的棋步與基準不同的局面數 |
| `policy_max_abs` | 全部 2187 個 logits 絕對差的最大值 (包含非法棋步的標籤) |
| `positions` / `positions_without_legal_moves` | 比較的局面數，以及因無合法棋步而從機率比較中排除的局面數 |
| `passed` / `failures` | 上限判定結果，以及超過上限的項目 |

由於會邊讀取局面邊逐 batch 進行比較，因此局面數沒有上限。因為會同時載入 2 種設定，GPU 記憶體會佔用相當於 2 個模型的容量。當 2 種設定相同、SFEN 格式不正確，或輸出包含非有限數值時，會發生錯誤並結束。`tensorrt-fp16` 適用於 token 輸入的模型。

`model_probe` 的 `parallel` 會使用保序平行 iterator API，`values` 則使用 value-only API。`values` 會以每批 `MAX_BATCH` 推論最多 1024 個局面，且 JSON 中的 `policy` 會是空陣列。這些 mode 無法覆寫輸入格式。

## 預先建立 TensorRT 引擎

`tensorrt_engine` example 會使用 token 格式與基本格式的模型，執行 1 列與最大 batch 的推論。
依條件區分的目錄中非空的 `.engine` 檔案，會作為工作階段可能產生或重複使用的候選檔案顯示於標準輸出。
每行的 `new` 代表新增，`updated` 代表大小或更新時間有變動，`existing` 代表執行前即存在的候選檔案。
即使只有既有的候選檔案，也會顯示相應訊息並成功結束。無法確定個別檔案是否實際用於推論。
在模型載入完成之前，請勿替換模型檔案。

```bash
cargo build --release -p rshogi-dl --features onnx --example tensorrt_engine
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/tensorrt_engine /path/to/model.onnx 0 16 /path/to/engine-cache --per-configuration
```

參數順序為 `MODEL DEVICE MAX_BATCH CACHE_DIR`。前 3 個參數請傳入與 USI 的 `DNN_Model`、`Device`、`DNN_Batch_Size` 相同的值。
預先建立時一律使用依條件區分的快取（`--per-configuration` 可省略）。
對局時請將 `TensorRTCacheDir` 設為相同的 `CACHE_DIR`，並設定 `TensorRTCachePerConfiguration=true`。
若僅替換外部權重檔案，請使用不同的 `CACHE_DIR`。
`--cuda-graph` 對應 `TensorRTGraph=true`，`--timing-cache` 對應 `TensorRTTimingCache=true`，`--context-memory-sharing` 對應 `TensorRTContextMemorySharing=true`，`--layer-norm-fp32` 對應 `TensorRTLayerNormFP32=true`。只要條件不同，引擎就會重新建立，因此請與對局時的設定保持一致。若有多張 GPU，請針對每個 `DEVICE` 各執行 1 次。

加上 `--cuda-graph` 即可同時預先建置一般引擎和列數固定為 `MAX_BATCH` 的 CUDA Graph 專用引擎。專用引擎存放在獨立的快取子目錄，因此首次使用時會重新建置，無法沿用先前建置的引擎。

`ModelEvaluator::with_tensorrt_graph` 在基本格式（float / u8）與 token 格式下，會使用最大 batch 專用的 CUDA Graph 工作階段。此功能需要 TensorRT、CUDA 12 runtime，以及 2 以上的 batch 上限。
補齊後的執行寬度若未達最大 batch，會改以一般的 TensorRT 工作階段執行。啟用 `ModelOptions::pad_to_graph` 時，會複製第一個局面以補齊至最大 batch，並僅回傳實際局面的 policy 與 value。
亦可透過 `ModelOptions::min_batch` 指定最小執行寬度。同時使用額外的 TensorRT batch profile 與 CUDA Graph 會發生錯誤。

若自行將輸入補齊至固定批次大小，請將設定、模型選項、輸入格式、是否接收 policy 輸出，以及建置器最佳化層級（`None` 或 `Some(0)` 至 `Some(5)`）傳給 `onnx::FixedBatchRunner<T, N>::new`。
基本格式使用 `<f32, 2>` 或未封裝的 `<u8, 2>`，token 格式使用 `<i64, 1>` 或 `<u8, 1>`。不接收 policy 輸出時，也可以使用僅輸出 value 的模型。
`run` 接收補齊至固定批次大小的輸入切片陣列與實際列數，只傳輸並檢查實際列的輸出，再將這些輸出傳給回呼函式。
請為每種批次大小建立一個工作階段，在 CUDA Graph 擷取完成前逐一執行各工作階段。建議在負責執行推論的執行緒上完成擷取，之後不要將 runner 移至其他執行緒。
固定批次引擎與可變批次引擎分開快取，依列數與最佳化層級分別儲存。

## policy 輸出的檢查方式

ONNX policy 輸出的有限性檢查預設會以每 64 個元素為單位進行掃描，並在遇到包含異常值的區塊時中止。
啟用 `policy-validation-reduction` feature 後，即使存在異常值，仍會掃描整個檢查範圍。
若要使用此功能，請在建置時指定 `--features onnx,policy-validation-reduction`。

## forward 的區段診斷

`inference-diagnostics` feature 會為 `Evaluator::inference_timings()` 新增固定長度且可 Copy 的累積快照。支援 ORT backend、ModelEvaluator 與 CachedEvaluator；未支援的 evaluator 則會回傳 None。未啟用此 feature 建置時，額外的計時器、計數器與快照 API 不會被編譯。

```bash
cargo build --release -p rshogi-dl --features onnx,inference-diagnostics --example benchmark
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --warmup 10 --iterations 100 < positions.sfen
```

`InferenceTimings` 會保存自 evaluator 建立以來的 `forward_calls`、`forward_failures`、`positions`，以及依 `InferenceStage` 順序排列的 7 個區段的 `calls`、`errors`、`nanoseconds`。calls 代表進入該區段的次數，而非輸入 bind 時個別 API 的呼叫次數。positions 也會包含失敗的 forward 所處理的局面。各項數值會在達到 u64::MAX 時飽和。可透過 `checked_since(before)` 取得同一 evaluator 的快照差值，若計數器發生倒退則回傳 None。快取的 clear / reset_stats 不會重設這些累積值。

| 區段 | 涵蓋的處理 |
|---|---|
| tensor_refs | 建立輸入 TensorRef，以及 u8 模型用的輸入轉換 |
| binding_setup | 建立輸出 MemoryInfo 與 binding |
| input_bind | 所有輸入的 bind |
| output_bind | 所有輸出的 bind |
| run_binding | ORT run_binding 與取得輸出的 wrapper |
| output_validation_copy | forward 內的 shape、有限性檢查與輸出複製 |
| cleanup | 釋放輸出、binding、MemoryInfo 與輸入 TensorRef |

basic / token 的 Position、value-only、保序平行 iterator、encoded scalar 與 encoded batch，都會量測各輸入格式共用的 forward。其中不包含輸入 encode、token 轉為 i64、快取比對、scalar adapter 的額外複製與模型載入。進入 forward 之前的參數錯誤與空 batch 也不會計入。forward 內部的 Result 錯誤會記錄失敗區段，以及截至當時已建立資源的 cleanup。複製前的 shape 與有限性檢查會維持不變。

benchmark 的 `inference_timings.warmup` / `cold` / `measured` 是各既有區段前後快照的差值。若僅有 cache hit，forward 的增量為 0。未支援的 evaluator 為 null；沒有獨立 cold 區段的 `onnx` mode，其 cold 也為 null，且不會為了診斷而執行額外的 forward。

所有區段皆為可能包含同步與傳輸在內的實際經過時間。請勿將 input/output bind 視為純粹的 host 處理時間，也不要將 run_binding 或 ORT 的 Node profile 視為單純的 GPU kernel 時間。由於計時器本身也會帶來額外負擔，請勿將診斷建置與一般建置的時間視為相同基準來比較。

在 Unix 上啟用 ONNX feature 的 example，會在釋放推論工作階段並 flush stdout/stderr 後結束處理程序，以避開 ORT 的 process-global 結束處理。發生執行錯誤或 flush 失敗時，會以非 0 狀態碼結束。

### 單獨量測基本格式的推論

`inference_call` 會從無讓子的初始局面以固定 seed 選取合法棋步，準備已完成編碼的實際局面 batch。經過 5 次預熱後，重複執行指定次數的 forward，並以 µs 輸出各區段與整體呼叫的平均時間。局面產生與編碼僅在量測前執行一次，並另行輸出其數值。請透過 `ORT_DYLIB_PATH` 與 `LD_LIBRARY_PATH` 指定 ORT、CUDA 與 TensorRT 的函式庫。

```bash
cargo build --release -j 4 -p rshogi-dl --features onnx,inference-diagnostics --example inference_call
target/release/examples/inference_call /path/to/model.onnx /path/to/trt-cache 80 500 --capacity 128
```

若將第 2 個參數設為快取路徑，會在 GPU 0 上使用 TensorRT FP16 與 CUDA EP。`--capacity` 用於指定最大推論寬度，省略時與執行寬度相同。預設會以 1 個 TensorRT 最佳化 profile 處理 1 到最大寬度的範圍。若指定 `--capacity 96 --profiles 16,32,48,64`，會劃分為 1–16、17–32、33–48、49–64、65–96 列的範圍，各範圍的最佳寬度即為該範圍的上限。載入模型時會為每個範圍建立工作階段，推論時再選取符合輸入列數的工作階段。上限須以不重複且遞增的正整數指定，且全部皆須小於 `--capacity`。在 Rust API 中請設定 `OnnxConfig::tensorrt_batch_profiles`。此設定專用於基本格式的 TensorRT 模型。針對 `TensorRTBatchProfiles` 的每個範圍（包含最後延伸至最大 batch 的範圍），會為每個推論 slot 各自建立獨立的 TensorRT 工作階段。載入時間與 GPU 記憶體使用量會隨範圍數量 × `InferenceSlots` 而增加。若將第 2 個參數設為 `cpu`，則會在 CPU 上執行。若加上 `--compare /path/to/reference.onnx`，會使用相同 execution provider 的單一 profile 載入參考模型，並在 2 組相同寬度的 batch 上輸出 value 與 policy 的位元一致性與最大絕對差。預設會將位元不一致視為錯誤。若要容許 FP16 kernel 之間的差異，請透過 `--compare-tolerance` 指定最大絕對差的容許值。使用 `--profile /path/to/prefix` 執行時，會儲存 ORT profile，可用於確認每個節點的 EP 配置。請將一般量測與取得 profile 分開執行。`--profile` 與 `--profiles` 無法同時使用。

若要比較 u8 格式，請在儲存庫根目錄執行以下指令。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py /path/to/model.onnx /path/to/model-u8.onnx
```

這會保留原模型的計算與輸出，並將輸入替換為 `input1_u8`（`[N,62,9,9]`）與 `input2_u8`（`[N,57,1,1]`）。透過 Cast 轉回 f32，並以 Expand 將持駒與將軍的 plane 擴展為 9×9。在 TensorRT 中使用時，預期會將包含此 Cast/Expand 在內的整個運算圖交由 TensorRT EP 執行。TensorRT 支援這項前處理。若運算圖遭到分割，導致動態形狀的中間張量成為 TensorRT EP 的輸入，可能會造成工作階段建立失敗。單一局面的輸入大小會從 38,556 B 縮減為 5,079 B，引擎會依據 ONNX 的輸入型別選擇路徑。轉換需要 ONNX IR 4 以上，以及預設 domain 的 opset 8 以上。

加上 `--packed` 後，二值 plane 會以每個元素 1 bit 打包。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py --packed /path/to/model.onnx /path/to/model-packed.onnx
```

輸入改為 uint8 的 `input1_packed`（`[N,628]`，盤面 62 個 plane 依 plane、格子的順序從低位元開始打包）與 `input2_packed`（`[N,8]`，持駒與將軍的 57 個 plane 每個 plane 1 bit），單一局面 636 B。運算圖開頭以 Cast、Mul、Floor、Sub、Reshape、Slice、Expand 還原為 f32 的 plane，因此原模型的計算使用相同的輸入值。不使用 BitShift。轉換條件與 u8 格式相同。
