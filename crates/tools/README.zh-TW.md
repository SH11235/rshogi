<!-- i18n-source: a2a2e966dec9699aa82e60f002a2c78cb0c3d71e -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi tools

用於將棋引擎對局評估、訓練資料產生與處理、效能量測及開局庫維護的命令列工具集。

## 依用途尋找

| 想做的事 | 入口 |
|---|---|
| 透過對局比較引擎實力 | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| 接續棋譜下完 1 局 | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| 使用 SPSA 調整搜尋常數 | [spsa](docs/spsa.md) / [維運手冊](docs/spsa_runbook.md) |
| 透過對局一次測量多個功能開關與係數的效果 | [spsa 的測量](docs/spsa.md#摂動だけを掛けて主効果を測る) / [spsa_main_effects](docs/spsa_main_effects.md) |
| 產生訓練資料 | [gensfen](docs/gensfen.md) / [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| 加工、前處理或重新評估訓練資料 | [如何選擇資料處理方式](docs/pack_tools.md) / [preprocess_psv](docs/preprocess_psv.md) / [rescore_psv](docs/rescore_psv.md) |
| 將 NNUE 的評估值與原訓練資料的評估值混合後用於蒸餾 | [psv_dual_label distill-scores](docs/psv_dual_label.md#nnue-の静的評価から蒸留用の-sidecar-を作る) |
| 製作 DL 訓練用資料 | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| 量測搜尋速度，比較兩個引擎在搜尋階段的效能 | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| 比較深度學習引擎的推論統計資料 | [search_only_ab](docs/search_only_ab.md#dl-エンジンを訪問数で比べる) |
| 驗證搜尋結果是否一致 | [compare_nodes](docs/compare_nodes.md) |
| 量測詰將棋的解題時間，檢查作品的餘詰、非限定與變同 | [mate_bench](docs/mate_bench.md) |
| 檢查 DL 策略/價值一致率及與訓練資料的重疊 | [dl_accuracy](docs/dl_accuracy.md) |
| 診斷或轉換 NNUE 模型 | [eval_sfens](docs/eval_sfens.md) / [resize_nnue_threat](docs/resize_nnue_threat.md) / [permute_nnue_ft](docs/permute_nnue_ft.md) |
| 保留原始分值並反覆編輯開局庫 | [book_merge](docs/book_merge.md) |
| 搜尋開局庫樹並登錄至來源資料 | [book_mine tree](docs/book_mine.md#tree-台帳を共有する独立した木) |
| 減少多台機器對同一局面的同時搜尋 | [book_mine tree serve](docs/book_mine.md#複数台での局面予約) |
| 輸出搜尋中的樹快照與接下來要搜尋的局面（可透過 `--memo-dir` 重複使用判定結果） | [book_mine tree estimate --snapshot-root](docs/book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) |
| 檢查與匯出開局庫來源資料（登錄與新增時會檢查手數的奇偶與行棋方是否一致） | [book_mine](docs/book_mine.md#元データの管理) |
| 將他人的對局與開局庫的 main 路線對照，根據各出口的勝、和、負，尋找勝負與開局庫數值相矛盾的出口與對局、對手的開局庫延伸得更遠的淺出口，以及出口局面評估值良好的對局 | [book_mine master game-exits](docs/book_mine.md#master-game-exits-他者の対局を-main-の線に当てた出口) |
| 沿著開局庫的主線前進，尋找打破循環的棋步 | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| 對局前確認開局庫選項 | [book_option_check](docs/book_option_check.md) |
| 從 GUI 或腳本呼叫工具 | [從其他程式呼叫工具](docs/job-interface.md) |
| 尋找其他工具 | [依用途分類的所有工具一覽](docs/tools-reference.md) |

## 建置與執行

請在儲存庫根目錄執行。所需的 Rust 環境請參閱[建置步驟](../../docs/build.zh-TW.md)。以下範例適用於 Bash / Git Bash；在 Windows 上執行檔會帶有 `.exe` 副檔名。

```bash
cargo build --release -p tools --bin benchmark
cargo run --release -p tools --bin benchmark -- --help
```

通常只要以 `--bin` 指定需要的工具。省略 `--bin` 時，會一併建置目前啟用的 feature 所包含的二進位檔。

### 依需求選擇 feature 與額外設定

預設啟用 `nnue-arch`、`dlshogi-onnx` 與 `kifu-player`。`kifu-player` 會建置棋譜檢視器 `kifu_player` 並啟用 CSA 重播功能（`csa-replay`）。僅在需要調整建置設定時參考下表。

| 目的 | 設定與參考 |
|---|---|
| 移除 TUI、ONNX 與 CSA 重播相依進行建置 | `--no-default-features --features nnue-arch`（不包含 `kifu_player`、`ek_testset`、`nyugyoku_metrics` 及 ONNX 相關工具） |
| 建置 `prepack_nnue` | `--features prepacked-nnue` |
| 採集搜尋樹內的局面及其靜態評估值 | `--features search-tree-sample`，詳見 [gensfen](docs/gensfen.md) |
| 針對單一 NNUE 架構高速建置 | [單一架構建置](docs/rescore_psv.md#単一構成の-build) |
| 在診斷工具中讀取非預設尺寸的 LayerStacks | `--features layerstacks-<尺寸>`，尺寸對應請參閱[NNUE 對應表](../../docs/nnue-supported-architectures.zh-TW.md#layerstacks) |
| 指定 LayerStacks 路由方式與進度係數 | [LayerStacks routing 對應表](docs/nnue-routing.md) |
| 確認 ONNX 模型輸入格式與支援的工具 | [ONNX 模型輸入](docs/onnx-models.md) |

## 快速開始

### 確認搜尋運作正常

無需外部模型，使用駒得評估執行一次短搜尋。主控台會輸出 NPS，並將結果 JSON 儲存至 `benchmark_results/`。

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

使用 NNUE 進行效能比較時，請明確指定 `--nnue-file` 與所需的 routing 設定。統一量測條件的方法請參閱 [benchmark](docs/benchmark.md) 或 [search_only_ab](docs/search_only_ab.md)。

### 兩個引擎的對局與統計

準備兩個已完成評估函式等初始設定的 USI 引擎並執行。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"

cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

- `--games 10` 為各方向 10 局，交換先後手共 20 局。重新執行時請指定新的輸出目錄。
- 比較棋力時，請準備每行一個局面的開始局面檔並以 `--startpos-file` 指定。省略時所有對局皆從初始局面開始。
- 使用相同二進位檔比較不同評估函式的範例、SPRT、中斷與錯誤處理請參閱 [tournament](docs/tournament.md)。
- 依對局條件，另請參閱[以 NPS 校正計時](docs/tournament.md#機械の速さによる時計の補正---nps-scaling)、[ponder 與 CPU 分配](docs/tournament.md#相手手番の思考ponder)、[引擎常駐數與記憶體](docs/tournament.md#エンジンの常駐数とメモリ)。
- 不完整對局紀錄的處理及引擎啟動時記憶體頁類型的檢視方式請參閱 [analyze_selfplay](docs/analyze_selfplay.md)。

### 產生與洗牌訓練資料

請將訓練資料、NNUE 模型與進度係數存放在儲存庫外的共用目錄中，並將該目錄路徑設定為環境變數 `SHOGI_DATA`。以下範例需事先準備好 `$SHOGI_DATA/nnue/model.bin`。

```bash
: "${SHOGI_DATA:?請設定 SHOGI_DATA}"
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"

cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

- `gensfen` 會在輸出目錄儲存 `gensfen.psv` 與結果 JSONL。`shuffle_psv` 以分塊大小處理以控制記憶體用量。
- 中斷與續跑條件請參閱 [gensfen](docs/gensfen.md) 與 [shuffle_psv](docs/shuffle_psv.md)。
- 需要進度係數等設定的 LayerStacks 模型請依[啟動時的設定條件](docs/nnue-routing.md#起動時の設定条件)指定。
- 訓練本身由外部訓練器執行。NNUE 訓練請參閱 [tatara](https://github.com/SH11235/tatara)。

其他訓練資料處理流程請參閱以下文件：

| 目的 | 參考 |
|---|---|
| 透過 MCTS 自我對局產生 HCPE3 訓練資料 | [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| 重新評估 PSV 中的局面（支援 TensorRT 的 CUDA Graph） | [rescore_psv](docs/rescore_psv.md) |
| 擷取入玉局面並替換評估值 | [psv_entered](docs/psv_entered.md) |
| 將 PSV 或 HCPE3 轉換為 DL 訓練樣本 | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| 將 ONNX 模型的預測融入 HCPE3 的策略與評估值，保留將死評分（絕對值大於或等於 30,000） | [relabel_hcpe3](docs/relabel_hcpe3.md) |
| 檢視訓練資料追加流程 | [訓練資料追加管線](docs/training_data_pipeline.md) |

## 一般注意事項

- 命令列工具的選項可透過 `cargo run --release -p tools --bin <名稱> -- --help` 確認。需要額外 feature 的工具請附上與建置時相同的 `--features`。
- 共用輸入檔案收集不會靜默略過無法讀取的目錄，而是直接回傳錯誤。
- 輸出保護、覆寫與續跑規則因工具而異，請參閱各工具的文件。
- Floodgate 的 HTTPS 取得使用作業系統憑證庫；精簡 Linux 容器中請安裝 `ca-certificates`。加密實作使用 `ring`，建置需要 C 編譯器，但不需 CMake 與 NASM。

## 相關資料

- [依用途分類的所有工具一覽](docs/tools-reference.md) / [命令範例集](examples/README.md)
- [HCPE 38 位元組格式與填充](docs/hcpe-format.md) / [LayerStacks routing 與進度係數](docs/nnue-routing.md) / [ONNX 模型輸入](docs/onnx-models.md)
- [CSA 連線用戶端步驟](../rshogi-csa-client/examples/README.md)
- CSA 紀錄分析與 KIF 轉換：[analyze_selfplay](docs/analyze_selfplay.md) / [jsonl_to_kif](docs/jsonl_to_kif.md)
- Policy/value 模型推論與搜尋 crate：[rshogi-dl](../rshogi-dl/README.zh-TW.md) / [rshogi-dl-usi](../rshogi-dl-usi/README.zh-TW.md)
