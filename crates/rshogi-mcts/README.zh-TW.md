<!-- i18n-source: 18e57894cbfede8af62398773da3efda9a9ddfdc -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi-mcts

這是使用 `rshogi-core` 棋盤與 `rshogi-dl::Evaluator` 的 MCTS。推論會依 evaluator 不同，以同步或多個 slot 執行。即使沒有 GPU 的 evaluator 也能使用。

使用 `Search::new(Config)` 建立搜尋器。呼叫 `Search::run` 時，需傳入局面、從起始局面開始的 `History`、evaluator、時間與 simulation 上限，以及停止旗標。結束時，即使發生推論錯誤，也會還原輸入局面與歷史紀錄。預設會在每次 run 時重新建構搜尋樹。若要沿用子樹，請在每次 run 之前呼叫 `Search::reuse_for_next_run(generation)`，並在評估器或推論設定變更，以及對局交界時更新世代。搜尋上限與結果中的走訪次數，計算的都是該次 run 的新增走訪次數。若一併呼叫 `set_next_run_root_visit_limit`，可僅針對下一次 run，限制根節點含繼承部分在內的已完成走訪次數。

對合法棋步的 logits 套用 temperature 並正規化，再以 `Q + cpuct * prior * sqrt(parent visits) / (1 + edge visits)` 進行選擇。未走訪棋步的 Q 為 0.5，同分時維持合法棋步的產生順序。value 為目前輪到下棋一方的勝率，向父節點 backup 時使用 `1-value`。

走訪次數為已完成的 simulation 次數。預設會將根節點的首次評估也算作一次。啟用 `outgoing_visit_stats` 後，節點的走訪次數與勝率總和只會計入從該節點下棋後的結果。根節點回報的新增走訪次數會是根節點各邊新增走訪次數的總和，而選擇時的 FPU 與 Q 的分母也會計入虛擬走訪。NN 評估次數會另外回傳。最佳棋步會優先選擇確定獲勝的棋步、避開確定落敗的棋步，其餘則依走訪次數與 prior 的順序選擇。走訪次數為 0 時，會回傳第一個合法棋步。即使 root 在內部判定為和局或依歷史紀錄已獲勝，只要仍有合法棋步，就會回傳 fallback。在 Try 規則下，會回傳能獲勝的玉將移動棋步。

`History` 會在從起始局面開始的所有棋步中，判定同一局面出現四次與連續將軍。`twofold_repetition` 會將範圍限制在包含搜尋根節點在內的最近 16 手，並檢查從最近一次相同局面至目前的將軍情況。`Config::hand_repetition` 的持駒優劣判定會在根節點以外的節點執行，檢查包含根節點之前對局歷史在內的最近 16 手。預設為停用。可選擇僅用於葉節點的值，或作為確定勝負回傳給父節點。

在 `history_window_repetition` 中，非根節點的葉節點會先確認手數上限，再以 2 手為間隔往回檢查 4～16 手前（含根節點之前）。以最先符合的相同局面或持駒優劣確定終局。短手數將死判定與 df-pn 的證明驗證也會使用相同的終局判定。以此方式確定的葉節點也能隨子樹一同繼承。循序搜尋的 `move_path_subtree_reuse` 會解除 arena 半容量的限制。在循序搜尋中，搜尋準備階段的壓縮重整最多會分配一般搜尋預算的一半。若中止壓縮重整，該搜尋樹會被捨棄，並以剩餘時間搜尋新的搜尋樹。在此模式的循序搜尋中，arena 空間不足的搜尋樹不會延續至下一次 run。

`draw_value_mode` 可將和局的價值設為固定 0.5（`Fixed`）、依前一手下棋者（`Mover`），或依根節點輪到下棋一方（`Root`）。選擇 `Mover` 時，不會將和局作為確定結果回傳給父節點，而是以造成和局的下棋者所對應的設定值為起點，每往回一手取一次補數回傳。當根節點本身即為千日手時，則回報根節點輪到下棋一方的設定值。

當 arena 達到上限時，會回傳已完成的搜尋結果。達到最大深度時會使用已取得的靜態 value，達到總手數上限時則判定為和局。由於無法強制中斷執行中的 backend forward，停止回應速度也會取決於單次推論時間。

`leaf_dfpn_nodes_limit` 設定（預設為 0，停用）用於指定單一未展開葉節點所使用的 df-pn 節點數。在葉節點證明無強制將死或達到節點數上限時，仍會繼續執行一般推論，並將判定類型與達上限時的預算繼承至子樹中。由於葉節點的 df-pn 會在收集批次期間循序執行，調高節點上限會增加收集所需的時間。

無論是根節點或葉節點，只要 df-pn 證明將死，就會使用置換表選擇攻方棋步，並針對守方的所有合法應手一路驗證至將死為止。在每條分支上，都會確認含對局歷史在內的千日手（含連續將軍）、手數上限、入玉宣言與 Try 規則，以及搜尋中同一局面出現 2 次與持駒優劣（各自啟用時）。驗證上限為根節點 16,384 個節點、葉節點 256 個節點。若分支還原失敗、依對局規則將死不成立，或無法在節點預算與時限內完成驗證，則改用 MCTS 搜尋。採用的將死手數為已驗證分支中最長者。

`leaf_mate_plies` 設定（預設為 0，停用）用於指定根節點以外的未展開葉節點在推論前檢查的將死手數上限，可設為 1、3 或 5。會沿著攻方的將軍與守方的所有合法應手展開檢查，並在所有證明將死的分支上確認對局規則。若攻方正被將軍，則會檢查能解除將軍的合法反將軍棋步。在未被將軍且剩餘 1 手的局面中，由於使用的是基於近距離將軍的 `mate_1ply`，因此可能會遺漏遠距離將軍等部分將死。判定完成的結果會保留在節點中，因此即使再次到達已取消推論的葉節點，也不會重複執行短手數判定。若同時啟用葉節點的 df-pn，則會對短手數判定未找到將死的葉節點執行 df-pn。

在 5 手判定中，若局面距離手數上限還有 5 手以上，對於不依賴對局歷史、僅靠棋盤上應手即可反證的結果，會以 64 bit 局面鍵值加以重複利用。槽位數為 524,288，項目總計 4 MiB。在共用搜尋樹中，所有 worker 會共用搜尋器的同一張表。若相同鍵值發生碰撞，可能會遺漏將死。

守方會先檢查玉將的移動，並在必要時才產生吃掉將軍棋子的棋步與合駒。將死搜尋期間的下棋動作只會更新對局規則所需的棋盤、持駒與歷史紀錄，並省略 NNUE 評估用棋子清單與攻擊範圍表的更新。

若要在 CPU 上量測短手數判定，請執行 `cargo run -j 4 --release -p rshogi-mcts --example short_mate_bench`。預設輸入為中盤的 3 個局面。若加上 `-- --stdin --derived --history-window-rules --iterations 100 < /path/to/positions.sfen`，則會以每行 1 個局面的 SFEN 為起點，一併檢查以合法棋步推進 2～6 手後的局面。`--history-window-rules` 會檢查 4～16 手前的重複局面與持駒優劣，並將手數上限設為 100000。衍生局面會將途中的棋步保留在歷史紀錄中。將死的第一手與手數會輸出至標準輸出，呼叫次數與平均時間則輸出至標準錯誤輸出。量測範圍為短手數判定，不包含 MCTS 與反證快取。使用 `--positions-only` 可將相同的輸入局面輸出為 SFEN。

## Leaf batch

透過 `Config { batch_size: 16, ..Config::default() }` 可指定單一批次合併葉節點的上限（1～1024）。
若為預設值 1，或 evaluator 未同時宣告輸入格式與 `encoded_batch_capacity`，則改用原本的 scalar loop。若後端的最大容量更小，則會限制在該容量以內。
在 Rust 中若以指定所有欄位的方式建構 `Config`，請加上 `batch_size: 1, max_batch_rows: 0`。

`max_batch_rows` 限制每次推論的輸入列數，含預讀，不含填補列。0 表示停用。啟用時須滿足 `batch_size ≥ 2` 且 `prefetch_rows < max_batch_rows ≤ batch_size`。啟用 `discard_pending_leaf_collisions` 後，`batch_size` 限制嘗試次數，`max_batch_rows` 限制輸入列數。

在批次處理中，每次處理葉節點都會對單一局面與歷史紀錄進行 undo / truncate 以重複使用。系統會預留尚未完成的葉節點，並在已完成走訪次數之外，另外保存一個整數 inflight。PUCT 的 Q 僅使用已完成部分的平均值，並透過搜尋項中的 `sqrt(parent visits + parent inflight)` 與 `1 + edge visits + edge inflight` 將預留納入考量。不會重複預留同一個未展開節點；若所有分支皆因預留而被佔滿，則立即處理該部分批次。根節點的首次評估會單獨進行。在預設設定下，遇到終局、已確定或達到深度上限的葉節點時，也會處理部分批次。

在循序搜尋中，也會預先保留未來將加入的合法棋步邊的容量。預設會在檢查完所有輸出後，依選擇順序展開並進行 backup。
若啟用 `immediate_known_leaves`，會當場反映終局、已確定或達到深度上限的葉節點；若啟用 `immediate_cache_hits`，則會當場反映命中 NN 快取的葉節點，並接著選擇下一個葉節點。若因即時反映使根節點結果確定，便會釋放剩餘的預留並結束搜尋。
上限是以已完成與預留的總和來控管，而結果中的 visits 僅回報已完成的部分。
啟用 `discard_pending_leaf_collisions` 時，也會往下走到等待推論的葉節點，並捨棄衝突路徑。虛擬走訪會保留至該批次推論完成為止，同時也會計入 Q 的分母。衝突、即時反映的已知葉節點與快取命中，皆各自視為收集寬度中的 1 次嘗試。已完成走訪次數的預算不含因衝突而捨棄的部分。
停止請求與時間上限會在收集葉節點期間，以及執行 forward 前一刻檢查。尚未開始的部分會釋放預留並捨棄；已開始的 forward 則會在完成後檢查所有輸出並加以反映。forward 本身不會強制中斷。

`batch_workspace_bytes()` 會回傳搜尋樹以外的批次工作區位元組數。在循序搜尋中，包含輸入與輸出、路徑、合法棋步、預留 metadata，以及對應節點與邊最大容量的 inflight 陣列。在共用搜尋中，則回傳在多次搜尋之間保留的推論緩衝區容量。allocator 的管理區域與 evaluator 本身的批次及快取區域則另行計算。

批次的選擇順序可能與 scalar 不同。請分別比較吞吐量的改善，以及搜尋品質與棋力。

### 共用樹搜尋

當 `Config::threads` 為 2～8 時，每個節點的邊會存放在連續陣列中。持有子節點的槽位會存放在與邊相同索引的另一個陣列中，並在建立第一個子節點時配置。此陣列也計入共用樹的記憶體上限。工作執行緒僅在搜尋期間借用搜尋樹。重複使用時，會在搜尋入口比對起始局面、棋步序列與世代，將所選的子節點設為新的根節點，並沿用走訪統計與證明結果。在判定明確指定的 `reuse_subtree_max_nodes` 與 `batch_tree_percent` 時，會計算候選節點數直到達到所需數量為止。

不再使用的搜尋樹會交由釋放執行緒處理。`Search::clear_shared_tree()` 與銷毀搜尋器時也會使用相同的回收流程。發生推論錯誤或停止後仍會保留已完成的統計資料；若搜尋工作執行緒或進度回呼函式發生 panic，則會在會合後捨棄搜尋樹。若要依序重建多個搜尋器並共用同一個回收目標，請將同一個 `SharedTreeMemory` 傳入 `Search::new_with_shared_tree_memory`。在銷毀搜尋器後，可呼叫 `SharedTreeMemory::drain()` 等待回收完成。將最後一個 handle 傳給 `shutdown()` 後，會關閉佇列並等待釋放執行緒結束。

在共用搜尋中，`tree_memory_mb` 是使用中與等待釋放的節點與邊合計上限（MiB）。設為 0 時會使用實體記憶體的一半；若偵測到的 Linux cgroup 限制低於實體記憶體總量，則使用該限制的一半；若無法取得記憶體容量，則為 4096 MiB。在循序搜尋中則是指定 arena 的容量，設為 0 時為 4096 MiB。當共用樹達到上限時，會在該步停止展開並回傳已完成的搜尋結果。可透過 `SearchResult::shared_memory_limit` 與 `Search::shared_tree_memory_stats()` 查看停止原因、已配置位元組數與等待釋放量。在循序搜尋中，則由 `memory_full` 與 `hashfull` 回報 arena 的狀態。

### 不使用 GPU 的固定走訪基準測試

`dl_search_bench` 以固定走訪次數或外部停止方式量測 DL USI 的搜尋效能。`default` 使用 USI 的預設搜尋設定；`dual-slot-batch` 則使用批次寬度 128、2 個推論槽位、951 MiB 的 FullPolicy 快取，以及葉節點的 5 手將死判定。USI 端的根節點 df-pn 與顯示處理不列入量測範圍。

```sh
CARGO_TARGET_DIR=target/dl-search-profiling \
RUSTFLAGS="-C target-cpu=native -C force-frame-pointers=yes" \
cargo build -j 4 --profile production-profiling -p rshogi-mcts --example dl_search_bench --features onnx

bench=target/dl-search-profiling/production-profiling/examples/dl_search_bench
"$bench" default 2048
"$bench" dual-slot-batch 12000 2
"$bench" dual-slot-batch 8000 3 middle --threads 2 --worker-batches 1 --delay-ms 3
"$bench" dual-slot-batch 12000 2 --positions /path/to/positions.sfen
"$bench" dual-slot-batch 10000000 1 --positions /path/to/positions.sfen --threads 2 --slots 4 \
  --delay-ms 8 --stop-ms 2000 --progress-ms 100
ORT_DYLIB_PATH=/path/to/libonnxruntime.so \
  "$bench" dual-slot-batch 1024 1 --positions /path/to/positions.sfen --model /path/to/model.onnx
perf record -e cycles:u -g -o target/dl-search-profiling/perf.data -- "$bench" dual-slot-batch 50000 3
perf report --stdio -i target/dl-search-profiling/perf.data
```

參數依序為設定、走訪上限、每個局面的重複次數。之後可指定內建局面名稱（`hirate`、`middle`、`tactical`、`drops`），或透過 `--positions` 指定每行 1 筆 SFEN 的檔案。省略 `--model` 時，會依據 basic 輸入回傳決定性的數值與 logits。`--model` 會使用 CPU 版 ONNX Runtime，並一併執行推論、輸出檢查與複製。此選項在建置時需要加上 `--features onnx`。

在量測每個局面之前，會先執行 1 次走訪以準備工作區。由於每次都會重建搜尋樹，但快取會在行程內保留，因此比較時請使用相同的局面順序與重複次數。`--threads` 為搜尋工作執行緒數、`--worker-batches` 為共用樹中各工作執行緒持有的批次數（1～2，預設為 2）、`--slots` 為推論槽位數、`--cache-mib` 為快取上限、`--prefetch-rows` 為共用樹中每個批次為預讀保留的列數（預設為 0）。`--delay-ms` 為單次模擬推論的耗時，包含預測值的產生時間（若產生時間超過此值則不額外等待）。`--stop-ms` 會在指定時間發出停止請求，並於 `stop_ms` 顯示到搜尋回傳為止的耗時。透過 `--progress-ms` 可設定搜尋期間產生主要變例的間隔。
`visits/s` 包含等待推論與結束處理的時間。Linux 上的 `process_cpu_us/visit` 為包含搜尋與推論在內的所有執行緒 CPU 時間。衝突次數、鎖定的等待次數與總時間會顯示於同一行；共用樹的提交等待時間，以及從完成通知到回收的每批次平均時間，則顯示於 `handoff` 行。同一行的 `max_pending_leaves` 是包含收集階段在內，需要推論且尚未反映的葉節點最大數量，`prefetched_rows` 為加入推論的預讀列數。為了量測此數值，bench 會在每個葉節點更新共用計數器。可透過 `cache_hits`、`nn_rows`、`nn_batches` 查看快取使用狀況，以及傳給後端的列數與呼叫次數。透過 `--tree-mib` 可指定搜尋樹容量；在共用搜尋中，`shared_tree` 行會顯示使用中與等待回收的位元組數、最舊一筆的等待回收時間，以及是否因達到上限而停止。最佳棋步、勝率的位元序列、PV 與根節點的完整走訪分布會顯示於 `result` 行。

循序批次搜尋在建立工作區時，會先將走訪預留與 blocked 旗標的容量配置到搜尋樹上限。
無論是同步批次或多個推論槽位，都會針對實際加入的節點與邊的範圍依序初始化。
`batch_workspace_bytes()` 包含預先保留的容量。
