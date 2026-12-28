<!-- i18n-source: 88650bf3c77eac89bf3e89f9feea483466e58268 -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi

以 Rust 撰寫的將棋引擎，以及開發該引擎使用的工具組。

[![Crates.io](https://img.shields.io/crates/v/rshogi-core.svg)](https://crates.io/crates/rshogi-core)
[![Documentation](https://docs.rs/rshogi-core/badge.svg)](https://docs.rs/rshogi-core)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg)](LICENSE)

## 從哪裡開始閱讀

| 想做的事 | 閱讀位置 |
|---|---|
| 在將棋 GUI 中使用引擎對局或研究局面 | [使用 USI 引擎](#使用-usi-引擎) |
| 產生與處理訓練資料、透過對局比較棋力、進行 SPSA 與整理開局庫 | [使用工具](#使用工具) |
| 讓引擎在 floodgate 等 CSA 伺服器上對局 | [使用 CSA 用戶端](#使用-csa-用戶端) |
| 將引擎整合至 Rust 應用程式或網頁應用程式 | [作為函式庫使用](#作為函式庫使用) |

## 特色

### 訓練資料、棋力評估與 SPSA 工具

- 支援產生訓練資料（`gensfen`）與重新計算評估值（`rescore_psv`）。重新計算評估值除了 NNUE 之外，
  也可以使用外部 USI 引擎或 ONNX 模型（基本 plane 格式與 dlshogi 發布的模型相容）。同時也提供去除重複與隨機洗牌等資料處理工具，
  專為處理億級規模的局面而設計。
- 支援引擎間的對局與透過 SPRT（以循序檢定判定實力差異的方法）比較棋力（`tournament`）、
  針對搜尋參數與 NNUE 權重進行 SPSA（依據對局結果調整參數的方法，`spsa`），
  以及建立與檢查開局庫（`book_mine`）。
- NNUE 的訓練使用位於另一個儲存庫的訓練程式 [tatara](https://github.com/SH11235/tatara)。
  將 tatara 訓練並匯出的模型指定給 `EvalFile` 即可使用。

### Policy/value 模型的 MCTS 引擎

- 除了 NNUE 引擎之外，還提供採用 ONNX policy/value 模型進行搜尋的 USI 引擎 `rshogi-dl-usi`。
  推論可在 CPU、CUDA、DirectML 以及 TensorRT (FP16) 上執行，並以多執行緒共同搜尋同一棵搜尋樹。
  支援葉節點與根節點的將死搜尋、搜尋樹沿用以及 ponder（[使用方式](#policyvalue-模型引擎)）。
- 模型的訓練程式（PyTorch）位於 [python/rshogi-dl](python/rshogi-dl/README.md)。

### 以單一二進位檔載入不同的評估函數模型

- 支援輸入特徵為 HalfKP、HalfKA、HalfKA_hm 的 NNUE。也能讀取依局面進度等條件切換輸出層的
  LayerStacks 結構，以及 PSQT、Threat 與 EffectBucket 擴充功能。
- 預設的 `edition-universal` 會從模型標頭讀取結構與維度，因此可以用同一個二進位檔載入並比較
  結構或維度不同的模型。若是在比賽或 SPRT 等需長時間使用同一模型的情境下，
  則可建置固定為該模型結構的二進位檔（[依 edition 建置](#依-edition-建置)）。
- 支援範圍整理於 [支援的 NNUE 架構](docs/nnue-supported-architectures.zh-TW.md)。

### 支援外部開局庫檔案

- 可直接使用文字格式開局庫 `.db`（`YANEURAOU-DB2016`）與二進位開局庫 `.ybb`（`YANE-BINBOOK-V1`）。
- 設定 `BookOnTheFly=true` 時，不會將開局庫載入記憶體，而是針對每個局面直接從檔案查詢。
  即使開局庫的大小超過記憶體容量也能使用。文字格式的 `.db` 必須事先依局面（SFEN）的字串順序排序。
- 支援疊加多個開局庫檔案。若將帶編號的小型檔案僅用於存放需要修改棋步的局面，
  引擎就會在查詢原本的大型開局庫之前先查詢該小型檔案。
- 可為先手與後手分別設定採用開局庫棋步的條件（與最佳棋步的評估值差距、搜尋深度下限）。
  詳情請參閱 [rshogi-book 的 README](crates/rshogi-book/README.zh-TW.md)。

### 詰將棋引擎

透過 `go mate` 以 df-pn（將死專用搜尋）檢查局面是否有將死，若有則回傳走法順序。
可依需求透過 USI 選項選擇搜尋方式。

| 想做的事 | 設定 |
|---|---|
| 快速得知是否能將死（走法順序不一定最短） | 預設（`MateShortest=Off`） |
| 例如判斷叫殺時，需要檢查大量無法將死的局面 | `MateMode=Speed` |
| 確認為最短並求得詰將棋的解題走法（不計無用合駒，相同手數時避免留有多餘持駒） | `MateShortest=Tsume` |
| 快速估算詰將棋的解題走法（不驗證是否為最短） | `MateShortest=Estimate` |
| 將所有合駒都計為應手，求得最短將死路線 | `MateShortest=All` |

`MateMode`（搜尋方式）與 `MateShortest`（決定回傳走法順序的方式）可搭配指定。
`MateMode` 的預設值 `Power` 優先考量解開長手數或高難度將死的能力。求取最短將死路線的設定，
會比只檢查能否將死花費更多時間。
設定詳情請參閱 [rshogi-usi 的 README](crates/rshogi-usi/README.zh-TW.md#將死搜尋-go-mate)。

### 入玉宣言搜尋

透過 `go declaration` 搜尋無論對手如何應對都能達成入玉宣言勝（或將死）的走法。在一般對局中，以 `GameDeclarationThreads` 分配執行緒後，
也會在接近宣言的局面下並行搜尋，並下出已證明的棋步（預設不使用）。
詳情請參閱 [rshogi-usi 的 README](crates/rshogi-usi/README.zh-TW.md)。

### 整合至網頁應用程式

- 引擎核心以 `rshogi-core` 發布於 crates.io。也可針對 WebAssembly 建置，
  並透過 `wasm-threads` 支援平行搜尋。[Ramu Shogi](https://ramu-shogi.sh11235.com/) 即採用此架構
  在瀏覽器中進行搜尋。
- 提供可從已完成的迭代接續中斷分析的 API（`AnalysisSession`）。

### CSA 對局伺服器與用戶端

- 透過 `csa_client` 將 USI 引擎連線至 floodgate 等 CSA 伺服器，不經由 GUI 即可進行連續對局。
- 在 Cloudflare Workers 上公開了採用 CSA 通訊協定的對局伺服器（`wss://rshogi-csa-server.sh11235.com`）。
  可指定相同的房間 ID 進行對局，或在大廳等候對手。無論是從不同機器讓自己的引擎
  互相對局以進行驗證，或是與他人的引擎對局都能使用。
- 相同的對局伺服器也可以在本機作為 TCP 伺服器執行（[CSA 伺服器](docs/csa-server/README.md)）。

### 獨創規則（選用）

- **跳過權（Pass）** - 可跳過 1 手的規則。可用於讓子等讓棋對局或作為趣味玩法
  （若要在搜尋中評估跳過權，建置時須加上 `search-pass-rules` feature。預設為停用）。

## 建置與使用方式

由於未提供預先建置的發布用二進位檔，請在 Rust 環境中自行建置。所需環境請參閱
[建置指南](docs/build.zh-TW.md#前置環境)。

此 workspace 除了 USI 引擎之外，還包含擁有超過 70 個二進位檔的 tools，以及 CSA 伺服器與用戶端。
執行 `cargo build --release` 時若未加上 `-p`，會建置上述所有 crate，將耗費大量時間與磁碟空間。
請使用 `-p` 與 `--bin` 只選擇需要的項目進行建置。在 Windows 上執行檔會加上 `.exe` 副檔名。

由於 `.cargo/config.toml` 指定了 `target-cpu=native`，建置時會啟用該機器的 SIMD 指令集（如 AVX2 等）。
因此產生的二進位檔可能無法在指令集不同的其他 CPU 上執行。若要在其他機器上使用，
請在該機器上建置。

### 使用 USI 引擎

```bash
# 對局用（最大化 LTO 的 production profile）。會產生 target/production/rshogi-usi
cargo build --profile production -p rshogi-usi

# 確認運作正常用（建置較快）。會產生 target/release/rshogi-usi
cargo build --release -p rshogi-usi
```

將產生的 `rshogi-usi` 註冊至將棋所或 ShogiGUI 等支援 USI 的 GUI 作為引擎。
由於未內附評估函數檔案，請自行準備 NNUE 模型並指定給 `EvalFile`
（若未指定，會讀取引擎工作目錄下的 `eval/nn.bin`）。這兩種建置皆採用預設的
`edition-universal`，會在執行時期自動辨識並載入對應的 NNUE。LayerStacks 模型也需設定分派方式等項目
（[支援的 NNUE 架構](docs/nnue-supported-architectures.zh-TW.md)）。
選項清單請參閱 [rshogi-usi 的 README](crates/rshogi-usi/README.zh-TW.md#usi-選項)。

### 使用工具

產生與處理訓練資料、透過對局比較棋力、進行 SPSA 與整理開局庫等工具皆位於 `tools` crate 中。
使用方式請參閱 [tools 的 README](crates/tools/README.zh-TW.md) 與 [依用途分類的所有工具一覽](crates/tools/docs/tools-reference.md)。

```bash
# 使用 --bin 只選擇要使用的工具。會產生 target/release/rescore_psv
cargo build --release -p tools --bin rescore_psv
```

執行 `cargo build --release -p tools` 時若未加上 `--bin`，會建置 tools 中的所有二進位檔。

### 使用 CSA 用戶端

```bash
# 會產生 target/release/csa_client
cargo build --release -p rshogi-csa-client
```

連線至 floodgate 以及加入公開對局伺服器（使用 `--target production` 搭配計時設定名稱 `--game-name`，
並指定房間 ID 或大廳）的步驟，請參閱 [CSA 用戶端](docs/csa-client.zh-TW.md#加入公開執行個體)。

### 作為函式庫使用

將 `rshogi-core` 加入 `Cargo.toml`。

```toml
[dependencies]
rshogi-core = "0.11"
```

最小搜尋範例與 NNUE 載入方式請參閱 [rshogi-core 的 README](crates/rshogi-core/README.zh-TW.md)，API 文件位於
[docs.rs](https://docs.rs/rshogi-core)。WebAssembly 的建置方式請參閱
[建置指南](docs/build.zh-TW.md#xtask-的-webassembly-target)，接續中斷的分析請參閱
[局面分析工作階段](docs/analysis-session.zh-TW.md)。

### 整個 workspace（開發用）

```bash
# 建置所有 crate（USI 引擎會在執行時期自動辨識並載入對應的 NNUE）
cargo build --release

# 執行測試
cargo test
```

### 依 edition 建置

若想在 `engines/` 中並列管理不同 NNUE 結構的二進位檔（用於 selfplay / SPRT / tournament 等），
可透過 `cargo xtask` 為每個 preset edition 分別建置獨立的二進位檔。

```bash
# 列出可用的 preset edition
cargo xtask list-editions

# 建置特定 preset（放置於 engines/rshogi-usi-<edition> 並記錄 .meta.toml）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# 一次建置多個 preset
cargo xtask build --edition X,Y
cargo xtask build --all-presets

# 在 edition 之外指定額外的 feature（放置於 engines/rshogi-usi-<edition>+mimalloc）
cargo xtask build --edition X --features mimalloc

# 列出 engines/ 底下的二進位檔（顯示 preset / commit / age / status）
cargo xtask list-binaries
```

詳情請參閱 [`docs/build.md`](docs/build.zh-TW.md)。
維護者專用的 crates.io publish、engine tag 與 GitHub Release 步驟請見 [RELEASING.md](RELEASING.md)。

## Policy/value 模型引擎

採用 ONNX policy/value 模型的 MCTS 引擎可透過 [rshogi-dl-usi](crates/rshogi-dl-usi/README.zh-TW.md) 使用。推論模組位於 [rshogi-dl](crates/rshogi-dl/README.zh-TW.md)，搜尋模組位於 [rshogi-mcts](crates/rshogi-mcts/README.zh-TW.md)。其模型格式與 NNUE 不同。

## Crate 結構

```
crates/
├── rshogi-core/                # 引擎核心函式庫（發布於 crates.io）
├── rshogi-usi/                 # USI 引擎執行檔
├── rshogi-book/                # 開局庫檔案的讀取與 probe
├── rshogi-book-file/           # 大型開局庫檔案的部分讀取、搜尋、擷取與合併
├── rshogi-csa/                 # CSA 格式棋譜解析與轉換為 USI
├── rshogi-csa-client/          # 將 USI 引擎連線至 CSA 伺服器的用戶端
├── rshogi-csa-server/          # CSA 對局伺服器的對局處理（與通訊方式無關的部分）
├── rshogi-csa-server-tcp/      # CSA 伺服器的 TCP 版本
├── rshogi-csa-server-workers/  # CSA 伺服器的 Cloudflare Workers 版本
├── rshogi-notation/             # 日文棋步記譜（KIF、KI2）與 BOD
├── rshogi-dl/                  # policy/value 模型的輸入與 ONNX 推論
├── rshogi-mcts/                # policy/value 模型的 MCTS 搜尋
├── rshogi-dl-usi/              # policy/value 模型的 USI 引擎執行檔
├── tools/                      # 對局評估、訓練資料、開局庫與量測工具組
└── xtask/                      # 依 edition 建置並放置至 engines/
```

## 使用此引擎的應用程式

- [Ramu Shogi](https://ramu-shogi.sh11235.com/) - 網頁版將棋應用程式。可載入本機的 NNUE 評估函數，
  用於對局或研究局面。此外也提供觀戰 CSA 伺服器對局與瀏覽棋譜等功能。

## 賽事成績

- 第 7 屆世界將棋 AI 電龍戰正賽 (2026-11)：以「Ramu Shogi」參賽，於決賽循環賽獲得第 3 名 (10 勝 8 敗)。
  [賽後回顧](https://sh11235.com/articles/denryusen7/)

## 參考與影響

本專案參考了將棋引擎 [YaneuraOu](https://github.com/yaneurao/YaneuraOu) 以及西洋棋引擎 [Stockfish](https://github.com/official-stockfish/Stockfish)。

## 支持開發

您可以透過 [GitHub Sponsors](https://github.com/sponsors/SH11235) 支持本專案的開發。選擇「レシピ」（配方）方案後，可以存取記錄評估函數訓練條件與對局結果的私有儲存庫，
以及 NNUE Lab 上的[贊助者實驗記錄](https://nnue-lab.sh11235.com/sponsor)（訓練曲線與對局結果）。這些內容為日文。

公開贊助者（依字母順序）：[ishidakei](https://github.com/ishidakei)、[yaneurao](https://github.com/yaneurao)

## 授權條款

GPL-3.0-or-later License - 詳情請參閱 [LICENSE](LICENSE)。
