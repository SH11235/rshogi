<!-- i18n-source: e2b02b73c932c22b1900dfbda75346db1e659338 -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi-dl-usi

這是使用 policy/value 模型的 MCTS USI 引擎。需要基本格式（basic）、`stm-tokens-v1` 格式或 `stm-tokens-v2-*` 格式的 ONNX 模型，以及支援 ONNX Runtime API 24 的共用函式庫。本引擎未隨附模型。

```bash
cargo build --release -p rshogi-dl-usi --features onnx
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/rshogi-dl-usi
```

用於比較、將 policy 輸出的有限性檢查切換為非短路掃描的 feature 為
`--features onnx,policy-validation-reduction`。預設為停用，對 NaN 與無限大的拒絕條件不變。

若要使用 pinned host memory 接收 CUDA 推論結果，請指定 `--features onnx,cuda-pinned-output`。預設為停用。

若要在基本 plane 輸入的 CUDA 推論中使用單一局面專用工作階段，請指定 `--features onnx,cuda-basic-single-row-session`。當 `DNN_Batch_Size` 設為 2 以上時，初始化階段會重新載入一次模型，這會影響啟動時間與記憶體使用量。

global allocator 預設為 [mimalloc](https://github.com/microsoft/mimalloc)。由於 `libmimalloc-sys` 會建置 C 原始碼，因此需要 C 編譯器。若要與系統記憶體配置器進行比較，請以 `--no-default-features --features onnx` 建置。

在 Windows 上，請將共用函式庫視為 `onnxruntime.dll`，並使用副檔名為 `.exe` 的執行檔。所需的 CUDA / cuDNN 等相依函式庫也請依照 runtime 的規格配置。

以下是啟動後的設定範例。

```text
usi
setoption name DNN_Model value /path/to/model.onnx
setoption name Device value 0
isready
position startpos moves 7g7f
go nodes 128
```

`DNN_Model` 指定具備以下規格的模型：input1 為 62 通道、input2 為 57 通道、policy 為 2187 logits、value 為輪到下棋一方經 sigmoid 轉換的期望得分。不支援的 shape 或非有限數值的輸出將會發生錯誤。

| 選項 | 預設 | 說明 |
|---|---|---|
| DNN_Model | model.onnx | ONNX 模型的路徑。相對路徑以處理程序的工作目錄為基準 |
| Device | 0 | CUDA device id。-1 為 CPU。在 `GpuProvider=DirectML` 下為 DXGI 介面卡編號 |
| CudaTF32 | true | 設為 false 時停用 CUDA TF32，設為 true 則維持 runtime 的預設設定。在 CPU 上無效 |
| TensorRT | false | 以 NVIDIA TensorRT 的 FP16 執行模型（同時支援 token 輸入與基本格式輸入） |
| TensorRTGraph | false | 在基本格式（float / u8）與 token 格式下，以 CUDA Graph 執行滿載批次。適用於 Linux 與 Windows 的 CUDA 12 |
| TensorRTCacheDir | 空 | TensorRT 引擎的快取存放目錄 |
| NNCacheMiB | 0 | raw policy/value 快取上限（MiB）。0 為停用，最大 1024 |
| DNN_Batch_Size | 1 | 單次推論合併的葉節點上限。在 `DiscardPendingLeafCollisions=true` 下為收集嘗試次數的上限。1〜256。1 為 scalar 搜尋 |
| MaxBatchRows | 0 | 每次推論的實際輸入列數上限，含預讀，不含填補列。0 表示停用。啟用時須滿足 `DNN_Batch_Size ≥ 2`, `PrefetchRows < MaxBatchRows ≤ DNN_Batch_Size` |
| InferenceSlots | 1 | 推論槽數量。1〜8。設為 2 以上時，會並行執行葉節點收集與多個批次推論 |
| TreeMemoryMB | 0 | 搜尋樹上限（MiB，0〜65536）。共用搜尋設為 0 時自動決定，序列搜尋設為 0 時為 4096 MiB |
| C_init | 150 | PUCT 初始係數的百分比。150 代表 1.5。1〜10000 |
| Softmax_Temperature | 100 | 合法棋步的 softmax 溫度百分比。100 代表 1.0。1〜10000 |
| MaxMovesToDraw | 512 | 包含起始局面手數在內的和局上限。0〜100000 手。0 視為 100000 手 |
| MoveOverhead | 50 | 從計時器扣除的緩衝時間（ms） |
| EnteringKingRule | CSARule27 | 現有 core 的入玉宣言規則 |
| FpuMode | Fixed | 未走訪棋步的價值。Fixed（0.5）、Cumulative（依每次選擇累積）、Visited（已走訪邊的總和） |
| OutgoingVisitStats | false | 將節點自身的評估排除在父節點統計之外，並將暫時走訪計入 FPU、Q 平均值與 PUCT 走訪次數 |
| FpuReductionMilli | 270 | 內部節點 FPU 調降係數的千倍值 |
| RootFpuReductionMilli | 0 | 根節點 FPU 調降係數的千倍值 |
| CpuctLogFactorMilli | 0 | 對數項係數的千倍值。0 為停用 |
| C_base | 28288 | 對數項的基準走訪次數。1〜1000000。當 CpuctLogFactorMilli 為 0 時不生效 |
| CpuctLogAddOne | false | 對數項的走訪次數加 1 |
| RootHasOwnCpuct | false | 在根節點使用專用的初始係數與對數項 |
| C_init_root | 150 | 根節點專用的 PUCT 初始係數百分比。1〜10000。僅在 RootHasOwnCpuct 為 true 時生效 |
| RootCpuctLogFactorMilli | 0 | 根節點專用的對數項係數的千倍值 |
| C_base_root | 28288 | 根節點專用的基準走訪次數。1〜1000000。僅在 RootHasOwnCpuct 為 true 且 RootCpuctLogFactorMilli 非 0 時生效 |
| RootCpuctLogAddOne | false | 根節點專用的對數項走訪次數加 1 |
| CpuctStdevScaleMilli | 0 | 以標準差校正搜尋係數的比例千倍值。0 為停用 |
| CpuctStdevPriorMilli | 200 | 勝率尺度下標準差先驗值的千倍值 |
| CpuctStdevPriorWeightMilli | 2000 | 變異數先驗值權重的千倍值 |
| StagedExpansion | false | 依與先驗機率成比例的時機，逐一將子節點加入選擇候選。不可與 `FpuMode=Visited`、根節點的 Dirichlet 雜訊、強制走訪、先驗機率提升併用 |
| RootExpansionTemperature | 100 | 依根節點勝率改變根節點先驗機率指數的溫度百倍值。100 為停用 |
| UCT_Threads | 1 | 搜尋同一棵樹的工作執行緒數。1〜8 |
| WorkerBatches | 2 | 在共用樹中各工作執行緒持有的批次數。1〜2。不影響 `UCT_Threads=1` 的序列搜尋 |
| Eval_Coef | 600 | 將勝率的對數勝算乘上此係數，以換算顯示用的分數。1〜10000 |
| ScoreFromBestMove | false | 設為 true 時，以根節點輪到下棋的一方為視角顯示最佳棋步的勝率。若最佳棋步尚未走訪或設為 false，則使用根節點的勝率 |
| PV_Interval | 0 | 搜尋期間輸出主要變例的最短間隔（ms）。0 表示僅在結束時輸出；正值會在 simulation 或推論批次完成時檢查間隔 |
| MultiPV | 1 | 1〜600。設為 2 以上時，在搜尋過程中與結束時顯示排名靠前候選棋步的主要變例。優先順序為確定勝利優先、確定落敗置後，同級則依走訪次數、先驗機率排序。各行的 nodes 為該候選棋步的已完成走訪次數；nps 為整體搜尋速度。各行的 score 由該候選棋步的勝率換算，第 1 行無論 ScoreFromBestMove 設定為何都使用最佳棋步的值；若未走訪則省略 score。若根節點可宣言勝，則僅顯示 1 行一般主要變例 |
| DebugMessage | false | 設為 true 時，在搜尋結束時顯示根節點所有候選棋步的走訪次數、先驗機率，以及從根節點輪到下棋的一方看來的勝率 q。未走訪棋步顯示 q none。行棋開始的區間統計顯示於 `turn_start` |
| Resign_Threshold | 0 | 認輸門檻（千分比，0〜1000）。最佳棋步的勝率低於此門檻即認輸。0 為停用。若尚未走訪，則不依勝率認輸 |
| UCT_NodeLimit | 10000000 | 包含繼承部分在內的根節點已完成走訪次數上限（最大 1000000000）。明確設為 0 時停用 |
| LoadModelOptions | false | 設為 true 時，在初始化與 isready 時載入與模型同目錄的設定檔 |
| DrawValueMode | Fixed | 和局的價值。Fixed 固定為 0.5；Mover 依剛下完上一手的一方選擇設定值；Root 依根節點輪到哪一方選擇設定值。Mover 模式下不會將和局作為確定結果回傳給父節點 |
| Draw_Value_Black / Draw_Value_White | 各 500 | Mover 用的先手／後手價值（0〜1000）。將設定值給剛下完這步棋的一方，對對手回傳補數。根節點本身的和局依根節點輪到哪一方的值回報 |
| DrawValueBlack / DrawValueWhite | 各 500 | Root 用的先手／後手價值（0〜1000）。根節點輪到下棋的一方使用設定值，對手使用其補數 |
| HandRepetitionMode | Disabled | 在非根節點中，比較最近 16 手內（包含根節點之前的對局歷程）相同棋盤面的持駒。LeafValue 會將持駒較優評為勝、較劣評為負來評估葉節點；Proven 則會將該勝負作為確定結果回傳給父節點 |
| TwofoldRepetition | false | 在包含根節點的搜尋過程中，若最近 16 手內再次出現相同局面則判和局，若為連續將軍則判將軍方落敗。根節點之前的歷程仍使用一般的四次重複判定 |
| HistoryWindowRepetition | false | 將新建立的非根葉節點重複局面判定切換為檢查 4〜16 手前的相同局面與持駒優劣。停用一般的四次相同局面判定、TwofoldRepetition 與 HandRepetitionMode |
| GenerateAllLegalMoves | true | 設為 false 時，省略步兵、角行、飛車可升變棋步的不升變選項，以及前進至敵陣第 2 段的香車不升變選項。`position` 的棋步序列仍會接受所有合法棋步 |
| Random_Ply | 0 | 進行隨機抽選的最終手數。0 為停用。優先處理根節點的確定結果與確定勝利的棋步。抽選時排除確定落敗的棋步，依走訪次數與先驗機率排序，取到第一個未走訪棋步或超出容許差棋步之前為止，依走訪次數的反溫度次方比例抽選。使用 OS 提供的亂數，無法透過指定 seed 重現 |
| Random_Temperature | 10000 | 用於走訪次數權重的溫度（千分比） |
| Random_Temperature_Drop | 1000 | 每 2 手的溫度遞減量（千分比，溫度下限為 0.1） |
| Random_Cutoff | 15 | 與首位棋步之間容許的勝率差（千分比） |
| Random_Cutoff_Drop | 0 | 每 2 手的容許差遞減量（千分比，容許差下限為 0） |
| PropagateOutcomeBounds | false | 將子節點的勝負上下限反轉後回傳給父節點，當上下限一致時即確定該局面結果。Mover 模式下不確定內部和局 |
| CorrectProvenValues | false | 在結果已確定的節點與其祖先節點中，將過去走訪的價值校正為確定值 |
| PreferMateDistance | false | 確定勝利的棋步優先選較短的，確定落敗的棋步優先選較長的 |
| BestMoveMode | LowerConfidenceBound | 優先順序為確定勝利、和局或未確定、確定落敗。Visits 在結果與有效將死距離條件相同時，選走訪次數最多的棋步。VisitGatedQ 在根節點結果未確定且基準棋步為中間順位的已走訪棋步時，對同順位且超過必要走訪次數的候選棋步以 Q 進行比較。LowerConfidenceBound 在同樣情況下，對走訪次數不低於走訪次數最多棋步一定比例的候選棋步，以勝率的下信賴界進行比較。兩者皆不可與 VisitLeadEarlyStop 同時使用。可與時間延長及依走訪分布提早結束併用，這類時間判定都以走訪次數居首的棋步為基準。在開局隨機抽選生效的手數內優先進行抽選 |
| BestQExponent | 40 | `VisitGatedQ` 在一般情況下使用的必要走訪比例指數 |
| BestQFloorMilli | 180 | `VisitGatedQ` 在一般情況下使用的必要走訪比例下限（千分比） |
| BestQStrictExponent | 25 | `VisitGatedQ` 在低走訪次數時使用的必要走訪比例指數 |
| BestQStrictFloorMilli | 325 | `VisitGatedQ` 在低走訪次數時使用的必要走訪比例下限（千分比） |
| BestQStrictBelowVisits | 100 | `VisitGatedQ` 中若根節點走訪次數低於此值，則套用低走訪次數條件 |
| BestLcbSpread | Fixed | `LowerConfidenceBound` 的標準誤差取法。Fixed 使用勝率尺度下 0.25 的固定標準差，Measured 使用由子節點價值平方和求得的標準誤差 |
| BestLcbStdevsMilli | 1960 | `LowerConfidenceBound` 中從平均值扣除的標準誤差倍數（千分比） |
| BestLcbMinVisitsMilli | 150 | `LowerConfidenceBound` 中參與比較的候選棋步所需、相對於走訪次數最多棋步的走訪次數比例（千分比）。恰好等於該比例的候選棋步也包含在內 |
| BestLcbInPV | false | 使用 `LowerConfidenceBound` 時，主要變例自第 2 手起也依相同規則選取 |
| VirtualLoss | false | 設為 true 時，將等待批次評估的走訪暫時視為勝率 0 計入邊的平均值，以選擇搜尋中的棋步 |
| DiscardPendingLeafCollisions | false | 捨棄碰撞到等待推論葉節點的嘗試，並保留暫時走訪直到批次結束。將 `DNN_Batch_Size` 作為嘗試次數上限 |
| GpuProvider | CUDA | `Device` 為 0 以上時的執行提供者。可選 CUDA 或 DirectML（僅限 Windows） |
| TensorRTCachePerConfiguration | false | 設為 true 時，依模型內容、GPU 名稱、`DNN_Batch_Size`、輸入格式、精度與 ONNX Runtime build 將快取分置於各自的子目錄。必須指定 `TensorRTCacheDir`，並使用 CUDA 12 runtime |
| TensorRTTimingCache | false | 設為 true 時，將 TensorRT builder 量測的各層執行時間儲存在 `TensorRTCacheDir` 根目錄下，供其他模型或 `DNN_Batch_Size` 建立引擎時重複使用。必須指定 `TensorRTCacheDir` |
| TensorRTContextMemorySharing | false | 設為 true 時，在 TensorRT 各執行 context 之間共用工作用 device 記憶體 |
| TensorRTLayerNormFP32 | false | 設為 true 時，在 TensorRT 的 FP16 引擎中以 FP32 執行 LayerNorm 內的 Pow 與 Reduce。引擎會重新建立在名稱包含 `layer-norm-fp32` 的子目錄中 |
| TensorRTBatchProfiles | `<empty>` | 基本格式 TensorRT 模型使用的額外批次上限，例如 `16,32,48,64`。請以遞增且不重複的方式指定 1 以上且小於 `DNN_Batch_Size` 的整數，`DNN_Batch_Size` 會自動加在末尾。留空時僅使用單一批次最佳化設定（profile）。與 token 格式或 `TensorRTGraph` 併用會發生錯誤 |
| InferenceThreads | 1 | ONNX Runtime 在單一運算內使用的執行緒數。1〜256。用於以多核心執行 `Device=-1` 的 CPU 推論 |
| NNCacheStorage | FullPolicy | 單筆快取儲存的 policy。FullPolicy 儲存全部 2187 個，LegalMoves 僅儲存合法棋步的部分 |
| NNCacheWays | 1 | 一個局面可放入的快取槽位數（1〜16）。1 表示由 hash 決定唯一位置，衝突時覆寫。2 以上時可放入連續槽位組中的任一位置。槽位已滿時，FullPolicy 替換最久未使用的槽位，LegalMoves 替換最早寫入的條目所在的槽位（條目本身仍依寫入順序從最舊的開始被覆寫）。FullPolicy 因每個槽位需記錄使用時刻，同樣 NNCacheMiB 下的條目數略為減少 |
| NNMinBatchSize | 1 | 最小執行寬度（1〜DNN_Batch_Size）。不足的列會複製相同局面填補，且僅使用實際局面的輸出 |
| TensorRTPadToGraph | false | 啟用 TensorRTGraph 時，將未滿的批次也填補至 DNN_Batch_Size 列並以 CUDA Graph 執行，捨棄填補列的輸出 |
| MoveHorizonTime | false | 依手數與 MaxMovesToDraw 計算最小、最佳與最大時間。設為 false 時採固定公式：剩餘時間的 1/30 加上加秒與讀秒 |
| NetworkDelay | 400 | 依手數分配時間公式中的通訊緩衝（ms） |
| NetworkDelay2 | 1400 | 同一公式中為防止固定總時限（無讀秒、無加秒）超時判負而從基本時間扣除的緩衝（ms） |
| MinimumThinkingTime | 2000 | 同一公式的最小思考時間（ms），以剩餘計時器時間優先 |
| SlowMover | 100 | 同一公式的最佳時間倍率（%） |
| RoundUpToFullSecond | true | 在同一公式中將思考時間無條件進位至整秒 |
| VisitLeadEarlyStop | false | 經過一般預算的 1/10 與最小時間後，若首位與比較對象棋步（通常為次位）的走訪次數差距大於預估剩餘走訪次數，則結束搜尋。若合法棋步只有一步，則在達到最小時間時結束。僅可在 BestMoveMode=Visits 時使用 |
| ExtendCloseSearch | false | 第 21 手起，若剩餘基本時間超過判定當時一般預算的 2 倍，且前兩名棋步的走訪次數接近或第二名勝率較高，則最多延長一次至原本的 2 倍 |
| VisitDistributionInterval | 100 | 每累積多少次根節點已完成走訪就比較一次分布 |
| MinVisitKLGainMicros | 0 | 若走訪分布相較上次的 KL 增量除以這段期間的走訪次數後低於設定值的百萬分之一，則在最小時間之後停止搜尋。0 為停用 |
| PolicyKLTime | false | 將走訪分布對策略的 KL 的 4 倍（限制在 0.5〜4 倍）乘上實際耗時校正前的一般預算。即使與 UseTimeHistory 併用，KL 校正帶來的增幅上限仍為原預算的 4 倍。遵守最小／最大時間與絕對期限，且在觸發 ExtendCloseSearch 延長後不再重新校正 |
| CompareConvergingLines | false | 在 VisitLeadEarlyStop 判定中，若於一般預算的 1/8 之後，首位與次位的主要變例在 2 手後或 4 手後匯合，則改與第三位比較 |
| LcbLeadEarlyStop | false | 經過一般預算的 1/10 與最小時間後，即使其他棋步各自獲得全部預估剩餘走訪次數、標準誤差隨之縮小，若仍沒有棋步能超過 `LowerConfidenceBound` 所選棋步的勝率信賴下界，就結束搜尋。這是近似判定：維持目前的平均值，不考慮所選棋步平均值下降的情況。未達 BestLcbMinVisitsMilli 比例的棋步不列入考量；若存在可能達到該比例的未走訪棋步，或走訪次數最多的棋步獲得全部剩餘走訪次數後，所選棋步可能低於該比例，則不結束。若只有一步合法棋步，則在到達最小時間時結束。僅在有剩餘基本時間時生效，且僅可在 BestMoveMode=LowerConfidenceBound 時使用。此判定不使用 CompareConvergingLines；ExtendCloseSearch 則在到達一般預算後再判斷是否延長 |
| FutileVisitsThresholdMilli | 0 | 在根節點，若棋步的走訪次數加上剩餘走訪次數上限後，仍未達走訪次數最多棋步之走訪次數的此比例（千分比），則不選擇該棋步。0 為停用。剩餘走訪次數上限取以下兩者的較小值：走訪次數上限的剩餘量；以及在有時間上限的搜尋中（含 `go movetime`），經過一般預算的 1/10 後，依此前的走訪速度與含 ExtendCloseSearch 可能延長在內的剩餘預算所估算的次數。PolicyKLTime 之後增加的預算不計入估算。若可選棋步只有被排除的棋步，則從中選擇 |
| UseTimeHistory | false | 將下一次的一般預算除以同一對局中「實際時間 ÷ 一般預算」的平均值。校正倍率為 0.5〜2 倍，並受最小／最大時間限制。在對局開始、結束、棋步回溯或分支時重設。若 GUI 每手僅傳送 `position sfen <現局面>`，歷程將每手重設而使校正無法生效 |
| CountBatchDuplicateMisses | false | 啟用快取且批次寬度為 2 以上時，每次搜尋會統計同一批次內與先前 miss 輸入相同的列數總和，並以 `info string nn_batch_duplicate_misses` 顯示。重複列仍會送入推論 |
| ImmediateCacheHits | false | 在收集批次期間，立即展開命中 NN 快取的葉節點，並將其走訪反映到下一次選擇。不額外補足已命中的推論列 |
| ImmediateKnownLeaves | false | 在收集批次期間，立即反映終局、已確定結果或達深度上限的葉節點並繼續收集。即時反映上限為 1 個批次的寬度 |
| BatchTreePercent | 0 | 每次開始收集批次時，最多收集至樹節點數的指定比例（1〜100%，無條件捨去，至少 1 列）。0 為停用。無論何種情況都以 `DNN_Batch_Size` 與評估器容量為上限 |
| PrefetchRows | 0 | 在每個批次中為預讀保留指定列數（須滿足 `UCT_Threads` 不小於 2、`NNCacheMiB` 不小於 1，且 `PrefetchRows` 小於 `DNN_Batch_Size`，不可與 `StagedExpansion` 併用）。葉節點僅收集扣除這些列後的數量，剩餘的列以及因葉節點不足而空出的列，會依選擇分數由高到低向下尋找未評估的局面來填補。若要在與不預讀時相同的葉節點數下比較，請將 `DNN_Batch_Size` 調高相同的數值。預讀結果僅存入 NN 快取，不會改變走訪次數與樹的統計。啟用時，以 `info string nn_prefetch_rows` 顯示每次搜尋的預讀列數。0 為停用 |
| ReuseSubtree | false | 若包含手數的起始 SFEN 相同且棋步序列延續，則繼承實際所下分支的走訪統計與主要變例 |
| ReuseSubtreeMaxNodes | 0 | 切換為根節點的子樹節點數上限。0 表示不限數量 |
| MovePathSubtreeReuse | false | 當 `ReuseSubtree=true` 時，也能重複使用 `DrawValueMode=Mover` 或因一般重複局面而確定結果的子樹。在序列搜尋中也涵蓋超過半數容量的子樹 |
| GraphSearch | false | 將經由不同棋步順序到達同一局面的子節點合併為一個節點，並根據節點自身的評估，以及依邊的走訪次數加權的子節點勝率，重新計算節點勝率。只有經由吃子、打入、升變，或步、香、桂的移動到達，且盤面與路徑上任何局面都不同的子節點，才會依手數共用；其餘子節點則依先前的棋步順序區分。僅在 `UCT_Threads=1` 時可用，無法與 `CorrectProvenValues`、`PV_Mate_Search_Threads`、`RootChildMateSearchThreads` 同時使用。不沿用搜尋樹，每步都以新樹搜尋。鍵與表（每個節點最多約 110 位元組，與 `TranspositionStats` 併用時約 150 位元組）會計入 `TreeMemoryMB`，因此節點數上限會降低 |
| TranspositionStats | false | 在不改變搜尋的情況下，每次搜尋皆以 `info string transpositions` 顯示新建立子節點的局面已在樹中的次數、依 `GraphSearch` 規則可共用的次數、經過這些節點的走訪次數；因千日手、連續將軍、搜尋內同一局面或持駒優劣而終止的葉節點數（`path_results`），其中祖先包含可共用節點的數量（`below_shared`），以及與該祖先之上的局面一致的數量（`crossing_shared`，其結果可能被其他棋步順序使用）。僅在 `UCT_Threads=1` 時可用。不使用 `GraphSearch` 時，計數所用的鍵與表（每個節點最多約 150 位元組）會在建立搜尋器時配置於 `TreeMemoryMB` 之外 |
| USI_Ponder | false | 支援 `go ponder` 與 `ponderhit`，並將主要變例中的應手附加於 `bestmove` |
| Stochastic_Ponder | false | ponder 期間退回預測棋步，改搜尋對手行棋的局面 |
| LeafMatePlies | 0 | 在非根的未展開局面中，推論前檢查短手數將死的上限（0、1、3、5）。0 為停用。確認將死的葉節點會直接確定勝利。 |
| LeafDfpnNodesLimit | 0 | 在非根的未展開局面中，推論前使用的 df-pn 節點數上限（0〜10000）。0 為停用。若同時啟用短手數判定，則僅檢查該判定未找到將死的葉節點。 |
| RootMateSearch | true | 在 CPU 專用執行緒上與 MCTS 並行執行根節點的 df-pn。若依對局歷程與手數上限確認將死，則採用其首手。即使在 MultiPV 模式下，也僅會以 `score mate` 顯示已證明的那一條路線，且不套用認輸門檻。 |
| RootDfpnNodesLimit | 0 | 根節點 df-pn 的節點數上限。0 表示無節點數上限。 |
| RootDfpnTimeMillis | 300 | 在計時搜尋中若 MCTS 先行結束，則從 `go` 起算最多等待 df-pn 結束到此時間（ms），同時套用該手的時間上限與絕對期限。設為 0、明確指定 `go nodes` 或收到 `stop` 時不額外等待。別名為 `DfPn_Min_Search_Millisecs`。 |
| DfPn_Hash | 2048 | 根節點 df-pn 使用的置換表大小（1〜4096 MiB）。啟用時會隨專用執行緒一併配置，並跨手重複使用該記憶體空間。 |
| PV_Mate_Search_Threads | 0 | 從根節點沿著走訪次數最多的棋步前進，以獨立執行緒的 df-pn 檢查未檢查局面（不含根節點）的執行緒數（0〜8）。0 為停用。經對照對局歷程與手數上限確認的將死，會作為該節點的勝局寫入搜尋樹。已檢查標記僅在該手的搜尋期間保留。無法與 `CorrectProvenValues` 同時使用。輔助執行緒會與搜尋執行緒及根節點 df-pn 共用 CPU。 |
| PV_Mate_Search_Nodes | 500000 | 主要變例上每個局面的 df-pn 節點數上限（1〜10000000）。置換表依節點數上限按比例配置 1〜1024 MiB。 |
| RootChildMateSearchThreads | 0 | 依走訪次數由多到少，以獨立執行緒的 df-pn 檢查根節點子節點的執行緒數（0〜8）。0 為停用。將死的處理及組合限制與 `PV_Mate_Search_Threads` 相同。與主要變例側分開記錄已檢查標記，同一局面也會依各自的節點數上限進行檢查。 |
| RootChildMateSearchNodes | 20000 | 每個根節點子節點的 df-pn 節點數上限（1〜10000000）。 |

根節點與葉節點的 df-pn 會遍歷守方的所有合法應手，在對局歷程與終局設定下確認所有分支都為將死後才會採用。若無法還原分支或耗盡驗證預算，則改用 MCTS 的搜尋結果。在根節點採用將死時，會顯示已驗證的最長分支。`LeafMatePlies` 也會針對所有證明將死的分支確認對局規則。判定細節與量測方式請參閱 [rshogi-mcts 的 README](../rshogi-mcts/README.zh-TW.md)。

根節點的 df-pn 在 `go ponder` 期間同樣會檢查 `position` 所指定的局面，並在 `ponderhit` 之後繼續同一次搜尋。在機率 ponder 期間，即使找到證明仍會繼續執行 MCTS，直到命中的 `ponderhit` 發生時才採用該證明；若預測落空則捨棄證明。證明僅用於該次行棋，並會在回收所有已送出的推論後才回傳棋步。先前的 `RootDfpnTimeMillis=0` 是用來解除該選項的時間上限，在計時搜尋中會套用「一般預算與絕對期限兩者較短者的一半，減去已經過時間」作為上限；現在則表示 MCTS 結束後額外等待的時間為 0，而 MCTS 執行期間 df-pn 仍會並行運作。

當 `ReuseSubtree=true` 時，GUI 會透過 `position` 傳送起始局面以及從該局面開始的所有棋步。`go nodes N` 為本次新增的已完成走訪次數上限。`UCT_NodeLimit` 套用於包含繼承部分在內的根節點已完成走訪次數，且對 ponder 與 infinite 也生效；若僅繼承部分就已達上限，則直接以該根節點的資訊回應。`info nodes` 與 NPS 依本次的已完成走訪次數計算，而候選棋步的比較則包含繼承部分。設為 `DebugMessage=true` 時，會顯示繼承走訪次數，以及各搜尋器依捨棄原因分類的累計次數。

重複使用子樹時，包含手數的起始 SFEN、至上一次為止的棋步序列，以及對局與設定的世代都必須完全一致。引擎會沿著新增的棋步選取子樹；若發生分支、回溯或遇到未展開的分支，則改用新的根節點。在 `DrawValueMode=Root` 的情況下，以及在一般重複判定中啟用 `TwofoldRepetition=true` 或 `HandRepetitionMode` 時，歷程延長後的局面也會改用新的根節點。在預設的重複使用方式下，若為 `DrawValueMode=Mover`，或子樹中包含因一般千日手或連續將軍而確定的結果，同樣會改用新的根節點。

當 `MovePathSubtreeReuse=true` 時，即使在 `DrawValueMode=Mover` 下，或子樹中包含因一般重複局面而確定的結果，仍可重複使用。無論採用哪種方式，將分支切換為根節點時，都會捨棄節點數超過 `ReuseSubtreeMaxNodes` 正值上限的子樹；但一般 ponder 在 `ponderhit` 時從同一根節點繼續搜尋不適用此上限。預設值 0 不設額外節點數限制。在共用搜尋中，僅在啟用 `ReuseSubtreeMaxNodes` 或 `BatchTreePercent` 時才會統計節點數。

共用搜尋會在下一次搜尋的入口將推進後的分支設為新的根節點，繼承走訪統計與證明，並將其餘部分的樹交由釋放執行緒處理。即使逾時或收到 `stop`，仍會確定根節點，僅省略額外搜尋。一般 ponder 的 `ponderhit` 會從同一根節點繼續，而機率 ponder 則會將根節點切換至對應應手的節點。已送出的推論會在搜尋匯合前完成回收。

在 `UCT_Threads=1` 下，採用預設重複使用方式時，若子樹的節點數或邊數超過各自容量的一半，會改用新的樹進行搜尋。設為 `MovePathSubtreeReuse=true` 時，最高達全容量的子樹都可作為重複使用候選。壓實重排會在下一次搜尋準備時執行；若因達到一般預算的一半、最小思考時間、`stop` 或 `ponderhit` 期限任一條件而中止，則會以剩餘時間改用新的樹搜尋。若因容量不足而停止，會回傳已完成的部分並捨棄該樹。

當 `HistoryWindowRepetition=true` 時，會包含對局歷程在內，由近至遠依序檢查 4、6、…、16 手前，一旦發現相同局面，或相同棋盤面且持駒有優劣之分的情況，即確定結果。相同局面首次再次出現判為和局，連續將軍方判負；相同棋盤面下，持駒較優判勝、較劣判負。新建立的非根葉節點會先判定手數上限。若視窗內無符合項目，則進入宣言勝或無合法棋步等局面判定。重複判定完全在歷程視窗內完成，不會進行一般的四次相同局面判定、`TwofoldRepetition` 或 `HandRepetitionMode` 判定。短手數將死判定與根／葉節點 df-pn 的證明驗證，也採用與 MCTS 相同的終局判定。此重複設定與其確定結果不會妨礙子樹重複使用。若因重複判定而終止的葉節點在實戰中被走出，則會以該局面作為根節點展開。

根節點專用的 cpuct 與 FPU 係數會在每次於新根節點進行選擇時套用。節點中累積的價值、平方偏差與已選擇先驗機率的總和不含係數，因此會直接繼承。走訪分布的 KL 會以新根節點各棋步的走訪次數作為初次基準。時間預算每次重新計算，對局中的時間使用紀錄則遵循 `UseTimeHistory` 的規則。

`Draw_Ply` 是 `MaxMovesToDraw` 的別名。`setoption` 對兩個名稱都以相同的範圍與單位接受設定，並採用最後一次成功接受的值。`usi` 中會宣告代表名稱。

若模型為 `model.onnx`，隨附設定檔名稱為 `model.onnx.ini`。檔案須為 UTF-8（可含 BOM），每行一項，例如 `Softmax_Temperature=174`。空白行與以 `#` 開頭的行會略過。透過 `setoption` 明確指定的設定（包含別名）具有較高優先權。已套用的值可從 `info string 名稱=值` 確認。未知的選項名稱、有誤的設定值（包含與明確指定重疊的行），以及在隨附檔案內指定模型路徑或載入開關，都會造成錯誤，且該檔案中的設定不會被套用。若檔案不存在或停用載入，則使用明確指定的值與引擎預設值。

在 `BestMoveMode=VisitGatedQ` 中，確定勝利最優先，確定和局與未確定並列中間順位，確定落敗置於最後。當根節點結果未確定，且基準棋步為中間順位的已走訪棋步時，會比較同順位的候選棋步。基準棋步為中間順位中走訪次數最多的棋步，若走訪次數相同則選 Q 較高者。Q 為從根節點輪到下棋的一方看來的走訪值平均（勝 1、負 0），確定和局則採用依設定決定的和局價值。

必要走訪比例的計算方式為：將與基準棋步的 Q 差值乘以 2 並限制在 0〜1 之間作為 d，公式為 `max((1 − d)^指數, 下限)`。唯有當候選棋步的走訪次數嚴格大於最多走訪次數與此比例的乘積時，才會切換為 Q 較高的棋步。若根節點未滿 100 次走訪，預設使用指數 25、下限 0.325；達 100 次走訪以上則使用指數 40、下限 0.18。

在 `BestMoveMode=LowerConfidenceBound` 中，順位與基準棋步與 VisitGatedQ 相同，但當多個棋步的走訪次數並列最多時，基準棋步取先驗機率較高者而非 Q 較高者。對同順位中走訪次數不低於基準棋步走訪次數 BestLcbMinVisitsMilli / 1000 倍的候選棋步，比較 Q 減去 k × 標準誤差所得的下信賴界，選取最大者（k 為 BestLcbStdevsMilli / 1000）。下信賴界相同時，依走訪次數、先驗機率的順序保留順位較高的棋步。標準誤差在 Fixed 下為 `0.25 / √(走訪次數 + 1)`，在 Measured 下為由子節點價值平方和求得的變異數除以走訪次數後的平方根。為避免少量走訪時變異數塌縮為 0，Measured 以權重 `1 / 走訪次數²` 混入勝率範圍內最大的變異數 0.25，子節點沒有統計時標準差取 0.5。確定和局的棋步寬度為 0。價值平方和僅在 Measured 時保存在獨立區域，因此樹的容量上限不變。

從根節點輪到下棋的一方來看，候選棋步的勝率在確定勝利時為 1.0、確定落敗時為 0.0，其餘情況則為已完成走訪的平均值。換算為 `score cp` 時，會將勝率限制在 0.001〜0.999 之間。

提早結束與時間延長僅在尚有剩餘基本時間的計時搜尋中生效，不適用於指定走訪次數、固定時間、無限制或僅有讀秒的情況。指定走訪次數時若同時附帶計時參數，也會採用固定公式。固定公式的最小時間為 0，若同時使用基本時間與讀秒，可能會在進入讀秒前就提前中止搜尋。

絕對期限從搜尋開始起算，為剩餘基本時間加上讀秒，再扣除 `MoveOverhead`。`NetworkDelay` 則是在依手數分配時間的公式中扣除。即使經過時間延長，仍以分配公式的最大時間與絕對期限為上限。

`Cumulative` 會從父節點的平均勝率扣除「係數 × 累積先驗機率的平方根」，下限為 0。父節點平均勝率的分母通常為已完成走訪次數，在 `OutgoingVisitStats=true` 下則為已完成走訪次數與暫時走訪次數的總和。

重複選擇同一棋步時，也會計入累積先驗機率。收集批次期間，若因預約而無法往下的子節點退回一層並在父節點重新選擇時，也會加上所選棋步的先驗機率。取消預約後累積值仍會保留。立即選擇確定勝利或沒有候選棋步時則不累加。

`Visited` 針對已有已完成走訪的邊，每條邊僅計算一次先驗機率，並直接使用調降後的數值。`FpuReductionMilli` 與 `RootFpuReductionMilli` 都以勝率尺度的千分比指定。

搜尋係數為 `初始值 + factor × ln(1 + (N + offset) / base)`。其中 N 為包含預約在內的父節點走訪次數，若啟用 AddOne 則 offset 為 1。若未啟用 `RootHasOwnCpuct`，根節點也採用與內部節點相同的設定。

依標準差進行的校正會將搜尋項乘上 `1 + scale × (標準差 / 先驗值 − 1)`。已完成走訪次數在 1 次以下時倍率為 1。標準差以勝率 0.5 為原點，依每次走訪權重為 1 的數值計算。在序列搜尋中，除了 `TreeMemoryMB` 的 arena 之外，啟用時還會依節點上限數量額外配置每個節點 4 位元組的累積 FPU 空間，以及 8 位元組的標準差校正空間。

支援 `go nodes`、`go movetime`、`go btime/wtime` 與 `binc/winc`、`byoyomi`、`go infinite`、`stop`。思考時間從收到 `go` 的時刻起算，包含前一次搜尋的回收、模型初始化與根節點準備。nodes 為已完成的 MCTS simulation 次數。在 `RootMateSearch=true` 且存在將死的局面下，依 df-pn 與 MCTS 的結束順序，`go nodes N` 的走訪次數或棋步可能會有所差異。depth 為主要變例的長度。序列搜尋的 hashfull 會以千分比顯示節點與邊兩種 arena 中使用率較高者。評估請求數輸出於 `info string evaluations`，實際 backend 呼叫次數輸出於 `nn_calls`，命中數輸出於 `cache_hits`，快取配置量輸出於 `cache_bytes`。

當 `DNN_Batch_Size > 1` 時，單一 worker 會預約多個尚未評估的葉節點並進行批次推論（`InferenceSlots=1` 時為同步推論，2 以上詳見後述）。`ImmediateCacheHits`、`ImmediateKnownLeaves` 與 `BatchTreePercent` 僅在 `DNN_Batch_Size` 為 2 以上時生效，其中 `ImmediateCacheHits` 另須設定 `NNCacheMiB > 0`。快取命中會計入該次收集寬度，已知的葉節點則可另外即時反映到相同寬度；若兩者同時啟用，單次收集最多可即時反映達收集寬度 2 倍的葉節點。初次 root 評估僅有 1 個局面，且依走訪次數、時間、stop 及可同時選擇的葉節點數量，也可能出現較小的批次。`DNN_Batch_Size` 是最大值，而非要求每次必定推論該數量的局面。走訪預約與已完成走訪次數分開計算，`go nodes` 與回報的 nodes 都以已完成的 simulation 次數為準。由於批次搜尋在評估前進行走訪預約會改變葉節點的選擇順序，因此不保證在相同 nodes 下與 scalar 搜尋得出一致的 bestmove、PV 或 value，也不保證速度或棋力提升。預設值 1 會維持 scalar 路徑。

在 `OutgoingVisitStats=true` 下，節點的走訪次數與勝率總和僅統計從該節點下棋後的結果。葉節點的初次評估會回傳給連向該葉節點的那條邊。根節點的初次評估也不計入 `go nodes`，`info nodes` 顯示的是通過根節點各邊的新增已完成走訪次數。與 `FpuMode=Cumulative` 搭配時，FPU 會將下棋結果總和除以已完成走訪與暫時走訪的總和，再依累積先驗機率調降。在此搭配下，當結果總和為 0 時，FPU 為 0。

在 `StagedExpansion=true` 下，將棋步依先驗機率降序排列，父節點每被走訪一次，就把 1 個席位分給「權重除以（已得席位數 + 1）」最大的棋步。席位分給尚未成為選擇候選的棋步時，該次走訪進入該棋步；否則僅在候選棋步之間以 PUCT 比較。未走訪的棋步不會透過 FPU 與候選競爭。從父節點發出的選擇次數包含等待推論的暫時走訪。若候選因已確定勝負等原因無法進入，即使席位尚未輪到，也會將下一個棋步加入候選。若候選只是在等待推論，則不加入下一個棋步，與其他等待推論的葉節點同樣處理。

以 `RootExpansionTemperature` 指定溫度 T 後，根節點的先驗機率變為 `prior^(w + (1 - w) / T)`（w 為根節點勝率）。勝率越低 T 的作用越強；T > 1 時先驗機率會變得較平坦。在 `StagedExpansion=true` 下僅用於席位分配的權重，不改變 PUCT 的先驗機率；在 `StagedExpansion=false` 下，將重新正規化後的值作為根節點 PUCT 的先驗機率。

在 `DiscardPendingLeafCollisions=true` 下，等待推論的葉節點也會納入選擇對象，並將發生碰撞的嘗試連同路徑一併捨棄。該路徑的暫時走訪在批次推論結束前，會計入 Q 的分母與搜尋項。快取命中與已知的葉節點會當場反映，且各自與碰撞一樣消耗 1 次嘗試；例如 `DNN_Batch_Size=128` 時最多為 128 次嘗試。為避免超過指定的已完成走訪次數，也會計算有效的預約數。在 `UCT_Threads=1` 下，即使 `InferenceSlots` 為 2 以上，負責操作搜尋樹的仍為單一執行緒，並依送出順序反映推論結果。

若在收集批次期間根節點結果已確定，則會取消尚未送出的推論列。此外，在 `DrawValueMode=Fixed` 下內部和局也會確定結果，因此可能會早於 `go nodes` 的上限結束搜尋。

僅在啟用批次時，會另起一行 `info string` 輸出 `nn_positions`（傳遞給 backend 的局面數）、`nn_batch_limit`（設定上限）、`nn_batch_mean`（nn_positions / nn_calls；若呼叫 0 次則為 0）、`mcts_batch_workspace_bytes`（預約與輸入輸出 buffer）、`cache_batch_workspace_bytes`（快取包裝層的批次用 buffer）。快取命中次數以局面數計算。現有的 `info string nn_calls ... cache_hits ... cache_bytes ...` 行格式維持不變。

`DNN_Batch_Size > 1` 時，`info string nn_batch_rows 1:2 3:5` 依列數遞增列出所有插槽合計的「列數:推論次數」。快取命中、終局和碰撞不佔列。沒有推論時僅顯示欄位名稱。設定 `DiscardPendingLeafCollisions=true`、`DNN_Batch_Size=48`、`MaxBatchRows=32` 後，嘗試 48 次或收集到 32 列就結束收集，預讀列從這 32 列中預留。執行寬度和填補設定不變。

`NNCacheStorage=LegalMoves` 在維持完整輸入比對的前提下，將單筆資料精簡為合法棋步的 label、乘上溫度前的 logit 與 value，使相同的 `NNCacheMiB` 能保存更多筆數。搜尋讀取到的數值與 FullPolicy 相同，但因替換方式（依寫入順序的環形緩衝區）不同，hit 數不會與 FullPolicy 一致。

`GpuProvider=DirectML` 需將包含 DirectML 的 Windows 版 ONNX Runtime（`onnxruntime.dll` 與 `DirectML.dll`）指定給 `ORT_DYLIB_PATH` 使用，也可在非 NVIDIA GPU 上運作。TensorRT、`CudaTF32` 與 面向 CUDA 的 build feature 不會生效。DirectML 不支援的運算會由 ONNX Runtime 在 CPU 上執行。

`TensorRTCachePerConfiguration=true` 的子目錄名稱由以下資訊組成：`.onnx` 檔案內容的雜湊值、CUDA Runtime 回報的 GPU 產品名稱、`DNN_Batch_Size`、輸入格式、精度設定，以及 ONNX Runtime build 資訊的雜湊值。即使更換模型、GPU、`DNN_Batch_Size` 或 ONNX Runtime，也不會誤載入舊引擎。不過 TensorRT、CUDA、驅動程式版本，以及放在 `.onnx` 外部的權重檔案並未包含在名稱中，更換這些項目時請變更 `TensorRTCacheDir`。

啟用 `TensorRTGraph=true` 後，CUDA Graph 工作階段會使用列數固定為 `DNN_Batch_Size` 的專用引擎。專用引擎與可變批次引擎的快取分別存放在不同目錄，因此首次使用時會重新建置專用引擎，無法沿用先前的快取。

指定 `TensorRTBatchProfiles` 時，會選擇可容納輸入列數的最小上限，並以針對該上限最佳化的工作階段推論實際列數。由於系統會針對每個區間（包含末尾到最大批次的區間）在每個推論槽建立獨立的 TensorRT 工作階段，模型載入時間與 GPU 記憶體使用量會隨「區間數 × `InferenceSlots`」增加。無論 `TensorRTCachePerConfiguration` 設定為何，快取都會依全部上限的組合與各個區間分開存放。

若要在 TensorRT 中使用以 `compact_basic_onnx.py` 轉換的 u8 模型，設計前提為整個計算圖都由 TensorRT EP 執行。TensorRT 已支援開頭的 Cast/Expand。若計算圖遭到分割，導致動態形狀的中間張量成為 TensorRT EP 的輸入，工作階段的建構可能會失敗。

`TensorRTTimingCache` 用於縮短第二個以後引擎的建立時間。使用計時快取建立的引擎，在各層實作的選擇上可能與未使用時不同，因此輸出數值的末幾位不一定完全一致。引擎的儲存位置會依計時快取、context 記憶體共用與 LayerNorm 的 FP32 設定組合分開存放。請僅放入由可信任機器產生的計時快取檔案。

設為 `USI_Ponder=true` 時接受的 `go ponder` 會暫停計時，直到收到 `ponderhit` 才開始按一般時間預算計時；收到 `stop` 則立即停止搜尋並回傳棋步。在 `USI_Ponder=true` 下，會將主要變例的第 2 手作為 `bestmove` 的 `ponder` 輸出。設為 `Stochastic_Ponder=true` 時，會退回 `position` 的最後一手，以搜尋對手行棋的局面，並在 hit 時再前進該棋步；若棋步序列為空，則退回一般 ponder。兩者預設皆為 false。ponder 期間收到 `isready` 時，會在維持搜尋的狀態下回傳 `readyok`。搜尋對手行棋局面期間，不會顯示途中的主要變例。hit 時即使 `ReuseSubtree=false`，仍會將預測棋步的分支繼承至該次搜尋；若希望在預測落空後也能繼續利用對手行棋的樹，請設為 `ReuseSubtree=true`。

不支援開局庫、`go depth`、`go mate` 與 `go searchmoves`。遇到不支援的 go 參數時不會靜默忽略，而是回報錯誤。`go infinite` 即使在搜尋樹已滿或終局時，仍會等到收到 stop 才回傳 bestmove；一般的 go 則可能因達到記憶體上限而提前結束。

在 GUI、現有的 tournament 或 CSA client 中，請將本引擎作為一般的外部 USI 引擎使用，並將 `DNN_Model` 等項目設為個別 USI 選項。不需指定 NNUE 的 EvalFile 或 edition。若要保留局面的棋步序列，請傳遞 `position startpos moves ...` 或起始 SFEN 搭配 moves。

`isready` 會在完成模型載入與一次 warmup 後才回傳 readyok。引擎不會將內部的和局評估作為 USI 的終局通知送出。在存在合法棋步的 root 會回傳 fallback，因此對局總手數上限與千日手裁定請與 runner 端保持一致。

當 `DNN_Batch_Size > 1` 時，除了 scalar warmup 外，還會在不經快取去重的情況下對指定的最大批次推論一次，完成後才回傳 readyok。模型的所有 input/output 都須支援動態批次。固定批次的模型、最大批次推論失敗或記憶體配置失敗都會明確回報錯誤，不會透過切換至 CPU、切換精度或縮小批次大小來重試。變更選項時，會先對執行中的搜尋進行 stop / join，再銷毀模型、快取與搜尋器，並於下一次 isready / go 時重建。搜尋過程中收到 isready 不會重建執行中的 session。

在 `UCT_Threads=2..8` 下，各工作執行緒會對同一棵樹進行選擇與展開。當 `WorkerBatches=2` 時，會在將其中一個批次送出推論的同時，以另一個批次收集葉節點。當 `WorkerBatches=1` 時，各工作執行緒會直接將批次送往空閒的推論槽，收到完成通知並將結果反映到樹上後，再收集下一批葉節點。批次工作區與葉節點將死搜尋器會在下一次搜尋中繼續使用。等待推論的葉節點數上限為 `UCT_Threads × WorkerBatches × DNN_Batch_Size`；等待數量越多，未反映的評估就越多，即使走訪次數相同，搜尋品質也可能下降。此模式需要 `DNN_Batch_Size > 1` 與 `InferenceSlots=2..8`，且無法與 `CorrectProvenValues=true` 併用。即使走訪次數相同，棋步與評估值仍可能因執行緒間的處理順序而不同。各節點的邊存放在連續陣列中，子節點由與對應邊相同索引的子槽單獨擁有。搜尋結束後的 `isready`、`usinewgame`、`gameover` 或設定變更時，會將舊根節點交給釋放執行緒處理。一般搜尋期間收到 `isready` 會推進重複使用世代，ponder 期間收到 `isready` 則會維持搜尋與世代並回傳 `readyok`。

共用搜尋的 `TreeMemoryMB` 是使用中與等待釋放兩者合計的節點、邊陣列與子節點擁有槽之安全上限。預設值 `0` 會取實體記憶體與可取得的執行環境上限兩者較小值的一半；若無法取得，則採用 4096 MiB。若下一次配置將超出上限，會停止展開並回傳該手已完成的部分，可從 `info string evaluations` 中的 `shared_memory_limit` 確認是否因達上限而停止。若要沿用先前的設定值，請明確指定 4096。設為 `DebugMessage=true` 時，會在 `info string tree` 輸出走訪次數、樹所佔位元組數以及等待釋放的相關資訊。

`InferenceSlots` 是所有工作執行緒共用的同時推論數量上限，實際可同時執行的數量為 `UCT_Threads × WorkerBatches` 與 `InferenceSlots` 兩者的較小值。每個推論槽都使用專屬的推論工作階段。當 `WorkerBatches=1` 且 `InferenceSlots >= UCT_Threads` 時，所有工作執行緒可同時發起推論；`UCT_Threads=4` 搭配 `InferenceSlots=2` 也是有效組合，推論槽滿載時會等待空位。`InferenceThreads` 為推論工作階段內部使用的 CPU 執行緒數。

`InferenceSlots=1` 會維持原本方式，在搜尋執行緒中進行同步推論。設為 2 以上時，會為每個推論槽建立使用相同模型、設定與裝置的推論工作階段。由於會在 `isready` 時依序完成各工作階段的建立與 warmup，各工作階段可共用同一個 `TensorRTCacheDir`。工作階段與輸入輸出緩衝區佔用的記憶體會隨推論槽數量增加。與 `DNN_Batch_Size=1` 併用時，會在 `isready` / `go` 發生錯誤。啟用 `TensorRTGraph=true` 時，會為每個推論槽建立 CUDA Graph 工作階段，並在 `isready` 的 warmup（執行數次滿載批次）期間完成 capture；此設計以 ONNX Runtime 的 TensorRT EP 會在 1 次一般執行後進行 capture 為前提（已在 ONNX Runtime 1.24 驗證）。

在 `UCT_Threads=1` 下，樹的更新以及 NN 快取的查詢與寫入都由搜尋執行緒執行，並依送出順序反映推論結果。因此在相同的初始狀態、推論槽數量與固定走訪次數下，搜尋結果不會受工作執行緒完成順序影響。因停止或到達期限而結束搜尋時，會先回收所有已送出的推論再回應，因此從 `stop` 到 `bestmove` 之間需要等待已送出推論的剩餘執行時間。`info string nn_calls` 與 `nn_positions` 為全部推論槽的總計。

`NNCacheMiB` 會比對所選格式的完整輸入，並保存套用合法棋步過濾與 temperature 之前的輸出。無論 `ReuseSubtree` 設定為何，快取在同一場對局中都會持續保留，僅於 `usinewgame` / `gameover` 與變更選項時銷毀。由於會在 `isready` 時配置並初始化指定容量，因此需要對應的常駐記憶體。上限僅套用於 key、輸出、中繼資料與特徵 buffer，不包含 allocator 的管理區域，以及模型、ORT 與搜尋樹的記憶體。此機制用於在固定走訪次數下維持一致的結果；在時間限制模式下，已完成走訪次數仍可能變動。

`UCT_Threads=1` 的 `TreeMemoryMB` 為 node / edge arena 的預算，設為 0 時會解析為 4096 MiB。單一條邊佔用 40 位元組，以中盤局面而言，1 GiB 約可容納 25〜30 萬個節點。除此之外，依啟用的功能而定，累積 FPU、標準差、勝負證明與葉節點將死紀錄等附帶陣列，依節點上限數量計算，每個節點最多還需約 24 B。在 Windows 的預設 allocator 下，預約這些容量時就會產生已認可記憶體用量（commit charge）。若在對局工具等環境中同時執行多個引擎，請明確指定各引擎的 `TreeMemoryMB`。

MCTS 的批次工作區與快取的批次工作區分屬獨立額度，會額外計入 `TreeMemoryMB` 與 `NNCacheMiB` 的預算之外。`mcts_batch_workspace_bytes` 包含所有推論槽的葉節點、路徑與輸入輸出緩衝區；在序列搜尋中，也包含對應 arena 上限的走訪預約區域。在共用樹搜尋中，走訪預約已納入節點與邊內，批次工作區的顯示值為各工作執行緒批次與搜尋工作區的總和。`UCT_Threads=1` 無論在同步批次或多推論槽模式下，都僅針對已加入樹中的節點與邊依序初始化預約中繼資料。多推論槽模式不會另行配置快取專用的批次工作區，而是重複使用各推論槽的緩衝區。即使 `NNCacheMiB=0`，仍需要 MCTS 的批次工作區；在預設的 `DNN_Batch_Size=1` 下，兩者皆為 0 B。

`stm-tokens-v1` 模型接收 int64 的 `tokens:[B,96]`，並回傳相同的 policy2187 / value1。建立輸入時，會將棋盤的 81 格與雙方各 7 個持駒計數欄位正規化為輪到下棋一方的視角，最後加上代表原本先手／後手的 token。輸入不包含對局歷程，千日手與連續將軍等裁定由搜尋端處理。中繼資料必須包含以下 3 個項目；未知格式、中繼資料不一致或 shape/dtype 不符都會造成載入錯誤。

| 中繼資料 | 值 |
|---|---|
| rshogi.input_format | stm-tokens-v1 |
| rshogi.policy_format | direction-destination-2187-v1 |
| rshogi.value_format | stm-expected-score-sigmoid-v1 |

`stm-tokens-v2-attacks`、`stm-tokens-v2-position`、`stm-tokens-v2-attacks-position` 模型接收 u8 的 `tokens:[B,W]`。前 96 欄與 `stm-tokens-v1` 的 token 相同，其後依序為 6 欄整體局面特徵（包含 `position` 的格式），以及 81×33 欄逐格的攻擊範圍與受攻狀態特徵（包含 `attacks` 的格式）。受攻狀態特徵表示該格棋子是否受到對方攻擊、是否受到對方攻擊且沒有己方保護，以及該棋子是否攻擊兩枚以上非步兵的對方棋子。中繼資料的 `rshogi.input_format` 填寫格式名稱，其餘兩項的值與 `stm-tokens-v1` 相同。整體局面特徵中，入玉宣言所需點數由 `EnteringKingRule` 產生，距離和局的手數由 `MaxMovesToDraw` 產生，因此請設為與訓練時相同的值。距離和局的手數也會納入推論快取的比對條件。

value 為輪到下棋一方的期望得分（勝 1、和局 0.5、負 0）。使用時請確保 `EnteringKingRule` 等設定與模型的訓練規則一致。token 格式的模型定義與 export 請參閱 [Python 套件](../../python/rshogi-dl/README.md)。現有 tools 的基本格式專用 API 不受理 token 模型。

啟用 `TensorRT=true` 需要支援 GPU 的 ONNX Runtime，以及對應其 TensorRT execution provider 的 NVIDIA TensorRT 函式庫。token 輸入與基本格式輸入（`input1`、`input2`）的模型都可使用，模型的輸入格式會在載入前依中繼資料判定。請將 `Device` 設為 CUDA device id。非 TensorRT 負責的運算會交由 ONNX Runtime 的 CUDA 等後端執行。TensorRT 的 FP16 與一般 CUDA 的推論數值可能會有差異。

初次執行 `isready` 時，會建構對應 1〜`DNN_Batch_Size` 輸入的 TensorRT 引擎。若需在多個處理程序中使用，請先以模型、設定與 GPU 相同的單一處理程序預先建立快取。包含以相同檔名替換模型在內，只要變更模型內容、批次最佳化設定、ONNX Runtime 或 TensorRT 版本，或更換 GPU，都請指定新的快取目錄。

`TensorRTGraph=true` 可用於基本格式（float / u8）與 token 格式，並需要 `TensorRT=true`、`DNN_Batch_Size > 1` 以及 CUDA 12 runtime（Linux 為 `libcudart.so.12`，Windows 為 `cudart64_12.dll`），且整個模型必須能完整分配給 TensorRT 執行。系統會配置滿載批次專用的工作階段與 GPU buffer；填補後（包含 `NNMinBatchSize`）執行寬度仍未達滿載的批次，則改以一般 TensorRT 工作階段執行。設為 `TensorRTPadToGraph=true` 時，會複製第一個局面將批次填滿，並僅回傳實際局面的輸出。擴大執行寬度後，即使是相同局面，數值仍可能產生差異。由於會消耗額外的 VRAM，特別是在多個引擎共用同一張 GPU 時，請確認速度與記憶體使用量。

`CudaTF32` 接受 `true` / `false`，變更時會重建模型與快取。若需嚴格比對 FP32 輸出，請使用 `CudaTF32=false` 與 `TensorRT=false`。由於 runtime 的預設 precision 可能允許 TF32，即使是相同的 float32 輸入輸出，仍可能與 CPU 產生差異。

處理 `quit` 時會向搜尋發出停止指示，並最多等待工作執行緒 250 ms。結束程序設有 500 ms 的期限，並會以剩餘時間嘗試對標準輸出與標準錯誤進行 flush，推論工作階段與搜尋樹的資源回收則交由 OS 處理。USI 回應會逐行 flush。由於 USI 協定不需要對 `quit` 回應，收到 `quit` 之後殘留的 `bestmove` 等輸出可能會被捨棄。遇到標準輸入的 EOF 時，會停止並 join 搜尋，並銷毀工作階段；在 Unix 上會先對標準輸出與標準錯誤執行 flush，再呼叫 `_exit` 以避開 ORT 的整個處理程序終止流程。若在結束前偵測到致命錯誤，將回傳非 0 的結束碼。

### 行棋開始的診斷

設為 `DebugMessage=true` 時，會在正式搜尋的 `bestmove` 之前輸出 1 行 `info string turn_start`。`mode` 的值在一般搜尋為 `go`，一般 ponder 命中與落空為 `ponder_hit`、`ponder_miss`，機率 ponder 為 `stochastic_hit`、`stochastic_miss`。miss 會在停止舊 ponder 並執行下一次 `go` 時輸出；單純結束 ponder 時不會輸出此行。

```text
info string turn_start mode=stochastic_miss ponder_go_us=-50000 ponderhit_us=- stop_us=0 position_us=100 go_us=120 stop_notified_us=90 old_inference_ready_us=410 old_apply_us=455 join_us=500 root_prepare_us=580 root_ready_us=850 first_leaf_us=930 first_submit_us=1000 first_ready_us=1400 root_transition_us=12 inherited_visits=72 go_wait_us=380 go_prepare_us=350 start_to_ready_us=1280 old_inference_wait_us=320 search_stop_us=- inference_status=ok old_inference_status=ok
```

時間戳記是以單調時鐘取得、單位為微秒的相對值。基準點在一般搜尋為收到 `go`，hit 為收到 `ponderhit`，miss 為收到先前的 `stop`；省略 `stop` 的 miss 則以 `go` 為基準。早於基準點的時間為負值，無對應事件的欄位以 `-` 表示。

| 欄位 | 說明 |
| --- | --- |
| `ponder_go_us`、`ponderhit_us`、`stop_us`、`position_us`、`go_us` | 收到輸入的時刻。`position_us` 在伴隨舊搜尋匯合的行棋時記錄 |
| `stop_notified_us`、`old_inference_ready_us`、`old_apply_us`、`join_us` | 通知舊搜尋停止、通知後最後一次推論完成、最後一次將結果反映至搜尋樹，以及舊搜尋執行緒匯合的時刻 |
| `root_prepare_us`、`root_ready_us` | 開始歷程比對與樹準備，以及確定根節點的時刻 |
| `first_leaf_us`、`first_submit_us`、`first_ready_us` | 開始第一次葉節點選擇、首次送出新推論的時刻，以及該推論成功的時刻。同步純量推論以呼叫評估器之前的一刻為界（包含評估器內的輸入產生），推論槽模式則以開始送入通道之前的一刻為界。若發生快取命中，則不會填入推論時刻 |
| `root_transition_us`、`inherited_visits` | 確定共用樹根節點並將舊根節點交給釋放執行緒所花費的時間，以及已確定根節點的繼承走訪次數 |
| `go_wait_us`、`go_prepare_us` | 收到 `go`（hit 時為 `ponderhit`）時等待殘留舊搜尋匯合的時間，以及從「收到指令」與「匯合完成」兩者較晚者起算至根節點確定的準備時間 |
| `start_to_ready_us` | 從收到 `go`（hit 時為 `ponderhit`）起至首次送出的推論完成為止的時間 |
| `old_inference_wait_us` | 從發出停止通知起至舊搜尋最後一次推論完成為止的時間。若量測對象的舊搜尋在停止後沒有新完成的推論則為 `0` |
| `inference_status`、`old_inference_status` | 分別代表正式搜尋與舊搜尋的狀態：推論送出或執行若有失敗為 `failed`，全數成功為 `ok`，未送出推論為 `-` |
| `search_stop_us` | 結束輸出此行之正式搜尋的 `stop` 接收時刻 |
