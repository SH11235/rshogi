<!-- i18n-source: e041ec2522cce76724714bfa8e3fe67c2e3d1a9e -->
[日本語](build.md) | [English](build.en.md) | [简体中文](build.zh-CN.md) | **繁體中文**

# 建置指南

本文件整理 rshogi-usi 二進位檔的建置步驟，以及用來管理多個 NNUE architecture 二進位檔的 `cargo xtask` workflow。
關於 crates.io publish 與 engine release 的發布步驟，請參閱 [RELEASING.md](../RELEASING.md)。

## 目錄

- [前置環境](#前置環境)
- [典型工作流程](#典型工作流程)
- [preset edition 的選擇方式](#preset-edition-的選擇方式)
- [cargo xtask 參考](#cargo-xtask-參考)
- [build manifest](#建置-manifest)
- [xtask 的 WebAssembly target](#xtask-的-webassembly-target)
- [build profile 的選用方式](#建置-profile-的選用方式)
- [與既有 build scripts 的關係](#與現有建置腳本的關係)

## 前置環境

- Rust toolchain（stable，依 `rust-toolchain.toml` 指定）
- Linux / macOS / Windows。在 x86_64 的 Windows / Linux 上，會透過 `.cargo/config.toml` 的 `target-cpu=native` 使用符合建置端 CPU 的指令集。若要散布至其他機器，請以符合目標執行環境 CPU 的設定進行建置。平行搜尋並不強制需要 AVX2。
- NNUE 模型需另外準備（啟動時以 `setoption name EvalFile value <path>` 指定）
- 執行 **LayerStack (LS) 系列 preset**（`edition-layerstacks*` 及 `edition-universal`）時，須明確指定符合模型的 bucket routing。`progresskpabs` 模型需指定以下項目：`setoption name LS_BUCKET_MODE value progresskpabs`、`setoption name LS_PROGRESS_BUCKETS value <訓練時的 bucket 數>`、`setoption name LS_PROGRESS_COEFF value <progress.bin path>`（bucket 數為 1 時不需指定）。若為依雙方玉將相對段數選擇 9 個 bucket 的模型，僅需指定 `setoption name LS_BUCKET_MODE value kingrank9`，並設為 `LS_PROGRESS_BUCKETS=0`、不指定 `LS_PROGRESS_COEFF`。無論是否啟用 `nnue-progress-diff` feature，都不會影響 routing 設定的必要性。HalfKX 單一 preset（`edition-halfkp-*` / `edition-halfka_hm_merged-*` 等）不經過 LS 路徑，因此不需設定。模型請置於 `$SHOGI_DATA/nnue/`，進度係數請置於 `$SHOGI_DATA/progress/`。包含 `progresskpabsq16` 在內，各種方式的差異與設定條件請參閱 [NNUE 支援對照表](nnue-supported-architectures.zh-TW.md#分派方式設定)。

## 典型工作流程

### 開發與除錯建置（單一二進位檔）

```bash
# 預設為 edition-universal（全 architecture 的 runtime dispatch）
cargo build --release

# 單元測試
cargo test
```

CI 的 `test` job 會使用 [cargo-nextest](https://nexte.st/) 執行測試（使用 `ci-test` profile）。在本機也能使用相同的 runner 執行。由於 doctest 不在 nextest 的涵蓋範圍內，需另外執行。

```bash
cargo install cargo-nextest --locked
cargo nextest run --workspace
cargo test --workspace --doc
```

`cargo build --release` 會產生 `target/release/rshogi-usi`（Windows 為 `.exe`）。請注意這是工作區，重新建置其他 preset 時會將其覆寫。

### CI 與相依套件稽核

`Rust CI` 會在 pull request 時，以及將 Rust 原始碼、Cargo 設定、`rust-toolchain.toml` 等變更 push 至 `main` 時執行驗證。`Security Audit` 會透過 `cargo audit --deny warnings` 檢查相依套件，亦會於每日 03:17 UTC 在預設分支上單獨執行。定期稽核會使用與一般建置及測試分開的並行執行配額，即使相依套件沒有變更，也能偵測到新發布的資安公告。

可透過以下指令執行 tracked file 的環境專屬路徑檢查，以及對應的正常與失敗情境測試。在 Windows 上請使用與 native Git 相同環境的 Git Bash。

```bash
bash scripts/check-tracked-abs-paths.sh
bash scripts/test-check-tracked-abs-paths.sh
```

檢查對象為 `check-tracked-abs-paths.sh` 中定義的根路徑，不包含 untracked file。若無法啟動 Git、無法辨識儲存庫，或無法讀取 index，也會以非零結束碼終止。

### 需要保留多個 architecture 二進位檔時（selfplay / SPRT / tournament）

使用 `cargo xtask` 可依不同 preset 以各自名稱放置於 `engines/` 底下：

```bash
# 查看可用的 preset
cargo xtask list-editions

# 建置單一 preset（放置於 engines/rshogi-usi-<preset>）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# 依序建置多個 preset（以逗號分隔，或多次指定 --edition）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt,layerstacks-halfka_hm_merged-1536x15x32-threat
cargo xtask build --edition X --edition Y

# 建置 list-editions 顯示的所有 preset
cargo xtask build --all-presets

# 加入與 Edition 軸正交的 opt-in feature（放置於 engines/rshogi-usi-<preset>+mimalloc）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc

# 以表格顯示 engines/ 底下的二進位檔清單與 manifest
cargo xtask list-binaries
```

建置完成後，會在每個二進位檔旁輸出 `<binary>.meta.toml`（記錄 commit hash / profile / built_at / rustc 等資訊，方便後續追蹤）。

## preset edition 的選擇方式

preset edition 是用來唯一決定 network architecture + LayerStack 組態 + activation 的 build target，採用 5 個類別 × 多個 concrete preset 的結構。

| 類別 | 用途 | preset 名稱範例 | 包含的 arch |
|---|---|---|---|
| **universal** | 應用程式 / 開發、標頭驅動的動態推論 | `edition-universal` | HalfKX / LS、全部 5 種 FT、任意維度 |
| **HalfKX family** | 對舊 NNUE 系列（HalfKP / HalfKa\*）進行 dispatch | `edition-halfkx`, `edition-halfkx-any` | 全部 HalfKX variant |
| **HalfKX specific** | HalfKX 單一 architecture 專用 | `edition-halfkp-crelu`, `edition-halfka_hm_merged-screlu` | 固定 1 種 architecture |
| **LayerStack family** | 對 LS 所有 FT / size / ext 進行 dispatch | `edition-layerstacks`, `edition-layerstacks-any-any-any` | 建置所包含的 LS 組態 |
| **LayerStack specific** | LS 單一組態專用、供 tournament 使用 | `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt` 等 | 固定 1 種組態 |

### 如何選擇（典型情境）

| 情境 | 選擇的 preset | 理由 |
|---|---|---|
| 使用 `cargo build` 沒有遇到問題 | `edition-universal`（= 預設值） | 於執行期建構支援的模型 |
| 想用同一個 NNUE 模型執行 SPRT / selfplay | specific preset（例如：`edition-layerstacks-halfka_hm_merged-1536x15x32-psqt`） | 針對特定模型組態精簡的專用建置 |
| 想在數個 HalfKX 系列模型間切換試用 | `edition-halfkx-any` | 以單一二進位檔涵蓋包含 activation 在內的所有 HalfKX |
| 想在不同 size 的 LS 系列模型間切換 | `edition-layerstacks-any-any-any` | 對 size / ext 進行 runtime dispatch |
| 想一次驗證所有 arch / 任意 size 的運作 | `edition-universal` | 透過標頭驅動，將支援的 family 整合至單一二進位檔 |

`edition-universal` 的通用實作會依據 HalfKX 與 LayerStacks 的維度動態配置緩衝區與 dense layer。HalfKX 會優先採用已知的 payload 大小，若未相符則使用標頭中的維度；LayerStacks 則使用標頭中的維度。因此，每次新增維度時，不需要增加 Cargo feature 與二進位檔。可支援 HalfKP / HalfKaSplit / HalfKaMerged / HalfKaHmSplit / HalfKaHmMerged、HalfKX 的 CReLU / SCReLU / PairwiseCReLU、LayerStacks 的 PSQT / Threat profile 0 / EffectBucket，以及 KingRank9 / ProgressKPAbs / ProgressKPAbsQ16 bucket mode。關於維度範圍與格式限制，請參閱 [NNUE 支援對照表](nnue-supported-architectures.zh-TW.md)。

在同時包含靜態 slot 的建置中，符合對應 FT 與維度且無擴充功能的 net 會以靜態實作載入。若使用 PSQT、Threat 或 effect bucket、指定 `ls_bucket=`、使用 prepacked 或 architecture override，或啟用 `nnue-progress-diff`，只要符合任一條件即採用通用實作。可從 rshogi-usi 載入日誌中的 `NNUE LayerStack implementation=static|dynamic` 確認所使用的實作方式。

另一方面，family / specific preset 仍沿用原本的 const-generic 實作。在比賽、selfplay、SPRT 等會長時間使用相同模型的情境下，建議選擇能獲得 SIMD 最佳化並消除 dispatch 額外負擔的 specific preset。universal 的目的在於模型相容性與散布大小，並非用來取代固定 edition。

### 命名規則

preset 名稱採用 `edition-{arch_class}-{slots...}` 格式：

- HalfKP：`edition-halfkp-{activation}`
- HalfKa\*（4 種 variant）：`edition-{arch}-{activation}`
- LayerStack：`edition-layerstacks-{ft}-{size}-{ext}`
- HalfKX family alias：`edition-halfkx` / `edition-halfkx-any`
- LS family alias：`edition-layerstacks[-any-any-any]`
- universal：`edition-universal`

LayerStacks 的 `{size}` 與 Cargo feature `layerstacks-{size}` 中間的數字，是指扣除 shortcut 後 `fc_0` 的活化輸出數量。例如 `2304x15x64` 在 `fc_0` 中有 15 個活化輸出與 1 個 shortcut，而 NNUE 標頭（header）中的 `l2` 則為輸出總數 `16`。

### slot 值的語意

| slot 值 | 意義 |
|---|---|
| 具體值（`1536x15x32`, `psqt`, `crelu`, `halfka_hm_merged` 等） | 編譯期固定，不支援該值以外的項目 |
| `none`（僅限 ext slot） | **明確指定**無擴充（與省略作區分） |
| `any` | runtime dispatch，將該軸的所有候選項目納入建置 |

| slot 類型 | 具體值 | `none` | `any` |
|---|---|:---:|:---:|
| activation (HalfKX) | `crelu` / `screlu` / `pairwise` | ✗ | ✓ |
| ft（LS / HalfKX 共通） | `halfkp` / `halfka_split` / `halfka_merged` / `halfka_hm_split` / `halfka_hm_merged` | ✗ | ✓ |
| size (LS) | 從[支援的 11 種組態](nnue-supported-architectures.zh-TW.md#layerstacks)中選擇 | ✗ | ✓ |
| ext (LS) | `psqt` / `threat` / `psqt_threat` / `threat256` / `threat512` / `threat768` / `threat_symdedup` / `threat512_symdedup` / `threat512_center_symdedup` / `threat512_compact_symdedup` / `threat512_compact_direct` | ✓ | ✓ |

- 除了 alias `edition-halfkx` / `edition-layerstacks` 之外，不可省略 slot。若想對所有候選項目進行 dispatch，請填寫 `any`。
- ext slot 僅會將列舉的擴充設為 ON，未列舉的擴充則設為 OFF。多個擴充請依字母順序以 `_` 連接（`psqt_threat`）。
- `threat256` 是在 1536x15x64 中使用 256 欄 Threat 的靜態 edition。
- `threat512` 是在 1024x15x64 / 1536x15x32 / 1536x15x64 / 2304x15x64 中使用 512 欄 Threat 的靜態 edition。`threat768` 則是在 1024x15x64 / 1536x15x64 / 2304x15x64 中使用 768 欄 Threat。格式與轉換方式請參閱 [`resize_nnue_threat`](../crates/tools/docs/resize_nnue_threat.md)。
- `edition-halfkx` 是 `edition-halfkx-any` 的簡稱，`edition-layerstacks` 是 `edition-layerstacks-any-any-any` 的簡稱。可透過 `cargo xtask list-editions` 確認可用的 preset。
- slot 之間以 `-` 分隔，slot 內的複合詞以 `_` 連接（與 tatara 的 `halfka-hm-merged` 相同的 architecture 在此寫為 `halfka_hm_merged`）。

## cargo xtask 參考

### `cargo xtask build`

建置 preset edition 並放置於 `engines/` 目錄下。

```
cargo xtask build [--edition <preset>[,<preset>...]] [--all-presets]
                  [--profile <name>] [--features <name>[,<name>...]] [--target <WASM target>]
```

- `--edition <name>` : preset edition（可省略 `edition-` 前綴）。可指定多個（以逗號分隔，或多次指定 `--edition`）。
- `--target <target>` : `wasm32-wasip1` / `wasm32-unknown-unknown`。省略時為 native。旗標與輸出檔名請參閱 [WASM target 的步驟](#xtask-的-webassembly-target)。
- `--all-presets`    : 依序建置 `list-editions` 中的所有 preset。與 `--edition` 互斥。
- `--profile <name>` : cargo profile。預設為 `production`（LTO=fat、Full LTO、單一 codegen unit）。`release` 適用於開發迭代（thin LTO），`profiling` 為附帶詳細除錯資訊的 release，`production-profiling` 為在 production 的最佳化條件下加入行號資訊的分析用 profile。`dev` 為 cargo 的預設除錯建置。
- `--features <name>` : 在 edition 之外額外啟用的 rshogi-usi 選用 feature。可指定多個（以逗號分隔，或多次指定 `--features`）。會套用到所有建置目標 edition（也可與 `--all-presets` 併用）。詳情請參閱下方的「額外 feature」。

建置完成後，會成對產生 `engines/rshogi-usi-<edition slug>` 與 `<binary>.meta.toml`。

#### 額外 feature (`--features`)

將與 Edition 軸正交的選用 feature（`mimalloc` / `prepacked-nnue` / `search-stats` / `nnue-stats` / `tt-trace` / `diagnostics` / `allocation-stats` / `tt-write-stats` 等）疊加到 preset edition 上建置。可指定的名稱必須定義於 `crates/rshogi-usi/Cargo.toml` 的 `[features]` 中，但下列項目會被拒絕：

- rshogi-usi 中不存在的名稱
- `default`（xtask 會透過 `--no-default-features` 將 edition 固定為單一項目）
- `edition-*`（edition 應透過 `--edition` 指定）
- edition 的組成元件：由 rshogi-core 任一 preset edition 打包的 feature（`mode-*` / `layerstack-arch` / `ft-*` / `layerstacks-<dims>` / `nnue-psqt` / `nnue-threat` / `nnue-effect-bucket` / `nnue-progress-diff` 等）。為避免產出 edition 名稱與實際組態不一致的二進位檔，請透過 `--edition` 選擇對應的 preset
- NNUE 結構家族：以 `threat-profile-*` / `threat-width-*` / `effect-bucket-*` 開頭的名稱，不論是否已打包至 preset 中，一律以整個家族為單位拒絕（因為會改變 Threat 維度或 EffectBucket 的形狀，僅允許透過 edition 選擇；同時也能避免日後新增 preset 時，導致可接受的名稱隨之變動）

xtask 不會檢查 feature 之間的互斥關係（`mimalloc` 與 `allocation-stats` 等），而是在執行 cargo build 時報錯偵測。

`use-lazy-evaluate` 在 TT hit 的非 PV 節點中不會重新評估 NNUE，而是重複使用 TT 中的評估值。由於置換表碰撞而使用其他局面的評估值會改變搜尋樹，因此啟用與停用時的搜尋節點數和棋步可能不同。Cargo 的預設建置和 `cargo xtask build` 均啟用此功能。xtask 仍接受明確指定的 `--features use-lazy-evaluate`。若使用 Cargo 的 `--no-default-features`，請同時指定 edition 和 `use-lazy-evaluate` 來啟用。在重複使用 TT 評估值的節點中，與 EvalHash hit 相同，不會更新 NNUE 累加器，後續進行評估的後代節點會從已計算的祖先節點套用差分更新或進行 refresh。對於祖先追溯範圍僅限於父節點的 threat / HalfKX 系列網路，refresh 次數會相應增加。progresskpabs 的 bucket 也會在該後代節點中從所有棋子重新計算。

#### 內嵌 SPSA 數值

在建置時透過環境變數 `RSHOGI_EMBED_SPSA_PARAMS` 傳入 `.params` 的絕對路徑，即可將這些數值作為搜尋的預設值內嵌至執行檔中。這樣不需隨附 `.params`，就能散布使用調校後數值運作的執行檔。

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset>
```

- 啟動時會套用這些數值，並將搜尋常數視為固定值處理。調校用的 `SPSA_*` / `SPSA_NET_*` 不會在 `usi` 中宣告（不會出現在 GUI 的設定畫面中，也不會因 GUI 送回預設值而覆寫內嵌的數值）。若透過 `setoption` 指定名稱仍可覆寫，也可使用 `engine_options.txt` 加以固定。由 `SPSAParamsFile` 指定的檔案或同目錄下的 `spsa.params`，也會在此基礎上疊加讀取。
- rshogi 的工具（`spsa`、`tournament` 等）只會對 `usi` 所宣告的選項傳送 `setoption`，因此 `--usi-option SPSA_*=...` 不會傳送至內嵌參數的執行檔。如果要調校的常數未被宣告，`spsa` 會報錯並中止。進行參數調校或變更常數的對局時，請使用未內嵌參數的建置。
- 數值會在建置時轉換為數值型別並內嵌，執行檔中不會保留 `.params` 的純文字內容。
- 啟動時會將 `info string SPSA params embedded: N parameters (clamped: M)` 輸出至標準輸出，其中 M 為因超出範圍而被截斷的數值數量。遇到未知的名稱行時會發出警告。若指定的檔案中沒有任何數值行，建置將會中止。
- 由於內嵌的數值會影響執行結果，`rshogi-usi --source-version` 的末尾會加上 `+embedded-spsa-<內容的 hash>`（僅限於在 git working tree 中建置且能取得原始碼 ID 時；若無法取得，則與其他 feature 相同顯示為 `unknown`）。
- 由於相對路徑會以 build script 的工作目錄（crate 的目錄）為基準而與預期不符，因此僅接受絕對路徑。

#### 固定搜尋參數以提升速度（`fixed-search-params`）

內嵌 SPSA 數值時加上 `fixed-search-params`，搜尋中讀取的參數會成為編譯期常數。數值相同時搜尋結果不變，速度更快：單執行緒 NPS 提升了約 3%（在 Ryzen 9 9955HX、AVX-512 上對一種 PGO + BOLT 組態的測量）。預設停用。

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset> --features fixed-search-params
```

- 必須指定 `RSHOGI_EMBED_SPSA_PARAMS`，否則建置會中止。數值的解讀方式與上一節相同。
- 啟動後無法變更參數。若透過 `setoption`、`SPSAParamsFile`、同目錄下的 `spsa.params` 或 `engine_options.txt` 指定與內嵌值不同的值，則不會套用，並輸出 `info string Warning: ... this build has fixed search parameters`。數值相同時不輸出任何訊息。
- 不能用於調校（SPSA）或變更參數的對局。`SPSA_NET_*`（評估函數權重的修正）仍可變更。
- `rshogi-usi --source-version` 中除內嵌值的 hash 外，還會加上 `fixed-search-params`。

#### 變更引擎名稱

在建置時傳入環境變數 `RSHOGI_ENGINE_NAME`，即可變更回覆給 `usi` 的引擎名稱（`id name`）。未指定時預設為 `RAMU`。在同一個 GUI 中註冊不同評估函數大小的執行檔時，可用此方式加以區分。

```bash
RSHOGI_ENGINE_NAME="RAMU 2304" cargo xtask build --edition <preset>
```

- 前後的空白字元會被移除。包含換行等控制字元的名稱（包括位於前後的情況）會導致建置中止。
- 名稱會以 UTF-8 原樣輸出，視 GUI 而定，日文等字元可能會顯示為亂碼，建議使用 ASCII 名稱。
- 由於引擎名稱不會影響搜尋結果，因此不包含在 `--source-version` 中。

#### 命名規則

- native: `engines/rshogi-usi-<edition slug>[+<feature>...][.exe]`
- WASM: `engines/rshogi-usi-<edition slug>[+<feature>...]--<target>.wasm`

- `<edition slug>` = 將 preset edition 去除 `edition-` 前綴後的字串
- `+<feature>` = 透過 `--features` 新增的 feature。會依名稱排序並去除重複後排列，因此無論指定順序為何，相同組態都會對應到相同名稱。若無額外新增則不會附加任何內容。由於 Edition 名稱使用 `-` 分隔 slot、slot 內的複合詞使用 `_`，且 feature 名稱也包含 `-`，因此採用不會與這些符號衝突的 `+` 作為分隔符號
- native 建置在 Windows 上會加上 `.exe` 副檔名（Linux/macOS 無副檔名）。WASM 則不論主機環境為何一律為 `.wasm`

範例：
```
edition=edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt

edition=edition-layerstacks-halfka_hm_merged-1536x15x32-none, features=search-stats,mimalloc
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc+search-stats
```

### `cargo xtask list-editions`

從 rshogi-core 的 Cargo.toml 中擷取並列出 `edition-*` preset。也可用來確認是否新增了 preset。

```bash
$ cargo xtask list-editions
edition-halfka_hm_merged-screlu
edition-halfkp-crelu
edition-halfkx
edition-halfkx-any
edition-layerstacks
edition-layerstacks-any-any-any
edition-layerstacks-halfka_hm_merged-1536x15x32-none
edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
...
edition-universal
```

### `cargo xtask list-binaries`

將 `engines/` 下的二進位檔連同 manifest 格式化顯示。以下的 commit ID 僅為範例。

```bash
$ cargo xtask list-binaries
BINARY                                            EDITION                                        PROFILE     COMMIT    AGE  SIZE    STATUS
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt    edition-layerstacks-halfka_hm_merged-1536x15x32-psqt    production  0123abcd  2h   2.9 MB  current
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-threat  edition-layerstacks-halfka_hm_merged-1536x15x32-threat  production  4567cdef  5d   2.8 MB  stale
```

STATUS 欄：

| 值 | 意義 |
|---|---|
| `current` | manifest 記錄的 commit 與 HEAD 一致 |
| `stale`   | 使用與 HEAD 不同的 commit 建置（已過時） |
| `dirty`   | 記錄 manifest 時 working tree 處於 dirty 狀態 |
| `(no manifest)` | 非透過 xtask 建置的二進位檔（缺少 `.meta.toml`，例如由使用者手動放置） |
| `(manifest broken)` | 存在 `.meta.toml` 但解析失敗（同時會在 stderr 輸出警告） |

## 建置 manifest

透過 xtask 建置時，會在同一目錄下寫出 `engines/<binary>.meta.toml`。這份 manifest 用於事後追蹤「這個二進位檔是由哪個 commit / profile 建置而成」。

範例（commit ID 僅為範例）：
```toml
schema_version = 1
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-psqt"
profile = "production"
commit = "0123abcd4567efab89abcdef0123456789abcdef"
commit_dirty = false
built_at = "2026-05-24T22:30:00+09:00"
rustc = "rustc 1.85.0 (abc 2026-01-01)"
binary = "rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt"
```

僅在使用 `--features` 建置時，才會在 `edition` 之後加入 `features`（未新增 feature 的建置會省略整個欄位，內容與上例相同）：

```toml
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-none"
features = ["mimalloc"]
```

在 `cargo xtask list-binaries` 的 EDITION 欄中，若有額外 feature，也會比照二進位檔名以 `<edition>+<feature>` 格式顯示。

指定 `--target` 時，也會記錄 `target = "wasm32-wasip1"` 等欄位。native 建置會省略此欄位，舊版 manifest 也能正常讀取，並視為無 target。

`cargo xtask list-binaries` 也能順利讀取舊版 v1 manifest（包含 `flavor` 欄位）而不會解析失敗（依 serde 預設行為靜默忽略未知欄位）。

| 欄位 | 內容 |
|---|---|
| `schema_version` | manifest schema version（目前為 1） |
| `edition` | 建置時使用的 preset edition 正式名稱 |
| `features` | 透過 `--features` 新增的 feature（已排序並去除重複）。若無新增則省略整個欄位 |
| `profile` | cargo profile 名稱 |
| `commit` | `git rev-parse HEAD` 的結果。取得失敗時為 `"unknown"` 並在 stderr 輸出警告 |
| `commit_dirty` | 建置時 `git status --porcelain` 是否非空 |
| `built_at` | 建置完成時間（本地時區，RFC3339） |
| `rustc` | `rustc --version` 的輸出。取得失敗時為 `"unknown"` 並在 stderr 輸出警告 |
| `binary` | 同目錄下二進位檔的檔名 |

manifest 用於 selfplay/SPRT 後的事後驗證（「跑出 Elo +93 的二進位檔是哪個 commit？」、「是不是 dirty build？」）。

## 建置 profile 的選用方式

`Cargo.toml` 中已定義的 profile：

| profile | 用途 | 設定 |
|---|---|---|
| `dev` (default) | 除錯 / 單元測試 | `opt-level=1`、`target/debug/` |
| `release` | 開發迭代、輕量 perf 比較 | `opt-level=3`、thin LTO、`target/release/` |
| `profiling` | perf 量測（release + 除錯資訊） | release + 保留除錯資訊 |
| `production` | 正式部署 / 公平 NPS 比較 | Full LTO、codegen_units=1、`panic=abort`、`target/production/` |
| `production-profiling` | 在 production 條件下對應原始碼行號 | 繼承 production、`debug="line-tables-only"`、`strip="none"` |

若要在正式條件下將效能熱點對應至原始碼行號，例如可以透過以下方式建置。

```bash
cargo run --release -p xtask -- build \
  --edition layerstacks-halfka_hm_merged-1536x15x32-none \
  --profile production-profiling
```

此 profile 僅保留行號資訊，目的不在提供詳細的變數與型別除錯資訊。在 Windows MSVC 環境下，對應的 PDB 會保留在 `target/production-profiling/` 中。xtask 只會將執行檔與 manifest 複製到 `engines/`，不包含 PDB。在重新建置並覆寫之前，請先將待分析的執行檔與對應的 PDB 一同備份移出。若要在其他位置分析二進位檔，也請準備同一次建置產出的 PDB。由於除錯資訊可能會改變程式碼配置，因此其二進位檔內容與執行速度不一定與 production 完全相同。進行速度的 A/B 比較時，兩邊應統一使用相同的 profile，切勿混用分析用建置。

xtask 的 `--profile` 預設為 `production`。在 SPRT 等棋力比較中，請統一使用相同的 profile。

PGO 建置請參閱 `scripts/build_pgo.sh`（以提升 NPS +6-7% 為目標，供正式量測前的最終衝刺使用）。

## 與現有建置腳本的關係

- `scripts/build_pgo.sh`：整合 profile-generate → benchmark → profile-use → build 流程。
  PGO 建置不在 xtask 整合範圍內。請直接執行 `bash scripts/build_pgo.sh --verify`。
- `scripts/build_*.sh`：臨時建置腳本只要直接指定易讀的 atomic feature 名稱
  （`layerstack-arch` / `layerstacks-*` / `nnue-psqt` / `nnue-threat`）即可運作。

也支援直接指定 `cargo build --features <atomic feature>`，
但建議新使用者透過 preset edition（`cargo xtask build --edition <name>`）進行建置。

tools（例如 `rescore_psv`、`gensfen` 等直接呼叫 rshogi-core NNUE 評估與搜尋的工具）也可以
搭配 `--no-default-features` 與 atomic feature 僅建置單一組態，速度會比預設建置更快。步驟請
參閱 [rescore_psv 的單一組態建置](../crates/tools/docs/rescore_psv.md#単一構成の-build)。

## L2=64 的 LayerStacks

`layerstacks-halfka_hm_merged-3072x15x64-none`、
`layerstacks-halfka_hm_merged-2304x15x64-none`、
`layerstacks-halfka_hm_merged-1536x15x64-none`、
`layerstacks-halfka_hm_merged-1024x15x64-none` 是 L1 層輸出 16、L2 層輸出 64（標頭為 `l2=16,l3=64`）的專用 edition。
請選擇 FT 寬度與 L2 寬度皆與模型相符的 edition。
`edition-universal` 會從標頭讀取維度，同時支援 L2=32 與 64。

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-3072x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1024x15x64-none --profile production
```

含 Threat 的網路，請選擇符合 FT 寬度與標頭 `ThreatWidth` 的 edition。
「全寬」列適用於省略 `ThreatWidth` 或明確指定其值等於 FT 寬度的情況。
本節列出的 FT 寬度為 1536、2304、3072 的 edition 皆包含 `nnue-progress-diff`。

| FT 寬度 | Threat 寬度 | edition |
|---:|---:|---|
| 1024 | 全寬 | `layerstacks-halfka_hm_merged-1024x15x64-threat` |
| 1024 | 512 | `layerstacks-halfka_hm_merged-1024x15x64-threat512` |
| 1024 | 768 | `layerstacks-halfka_hm_merged-1024x15x64-threat768` |
| 1536 | 全寬 | `layerstacks-halfka_hm_merged-1536x15x64-threat` |
| 1536 | 256 | `layerstacks-halfka_hm_merged-1536x15x64-threat256` |
| 1536 | 512 | `layerstacks-halfka_hm_merged-1536x15x64-threat512` |
| 1536 | 768 | `layerstacks-halfka_hm_merged-1536x15x64-threat768` |
| 2304 | 全寬 | `layerstacks-halfka_hm_merged-2304x15x64-threat` |
| 2304 | 512 | `layerstacks-halfka_hm_merged-2304x15x64-threat512` |
| 2304 | 768 | `layerstacks-halfka_hm_merged-2304x15x64-threat768` |

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat512 --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-threat768 --profile production
```

在 AVX2 以上的環境中，L2 層輸出 32 的專用路徑會使用寬度為 32 的融合輸出 kernel。輸出 64 則
將活化與輸出層的內積融合，若啟用 AVX512BW 則一次處理 64 個元素。若有 VNNI 則使用 4 項乘加指令。
其他 AVX2 環境則每次處理 32 個元素，最後僅做一次水平加總。每次評估皆不配置堆積記憶體。

## LayerStacks-DenseConcat

LayerStacks-DenseConcat 會活化 `fc_0` 的全部 16 個輸出，並將 160 個元素傳遞給 `fc_2`。

標頭含有 `Head=DenseConcat,` 的模型，請使用符合 FT 種類、FT 寬度與 Threat 寬度的固定 edition。
HalfKaMerged 僅提供 FT 寬度 1024 / 1536 且 Threat 512 的 preset，其餘 preset 皆用於 HalfKaHmMerged。
所有組態皆包含 `nnue-progress-diff`。

| Threat | 1024-16-64 的 xtask preset | 1536-16-64 的 xtask preset | 2304-16-64 的 xtask preset |
|---|---|---|---|
| 無 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-none` |
| 全寬 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat` |
| 256 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat256` | — |
| 512 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat512` |
| 768 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat768` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat768` |

針對含有 `PinnedPieces=1` 的 full Threat 模型，請指定對應的靜態 Threat edition 與 `king-features`。
1536×16×64、Threat 寬度為 512 時，使用 `--no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512,king-features`。

FT 寬度為 768、Threat 部分寬度為 256 時，使用 `layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256`。
若要對 `ThreatProfile=10` 的模型逐局面重新計算，請在靜態 Threat edition 加上 `threat-refresh`。
例如，FT 寬度為 768、Threat 部分寬度為 256 時，可使用 `cargo build --release -p rshogi-usi --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256,threat-refresh` 進行建置。
此組態可載入 `Threat=96320` 以及帶有受保護標記的 `Threat=192640,ThreatDefended=1`。

FT 寬度 4096 / 6144 / 8192 / 12288 的 xtask preset 為
`layerstacks-dense-concat-halfka_hm_merged-<FT寬度>x16x64-<後綴>`。

| FT 寬度 | 無 Threat | Threat 全寬 | Threat 部分寬度 |
|---|---|---|---|
| 4096 | `none` | `threat` | — |
| 6144 | `none` | `threat` | `threat3072` |
| 8192 | `none` | `threat` | `threat2816` |
| 12288 | `none` | `threat` | — |

對於部分寬度的 Threat，在每個視角下，將 Threat 值加到 FT 前後兩半的起始欄，各涵蓋指定寬度一半的欄數。
在啟用 AVX-512 VNNI 的建置，以及啟用 AVX2 且未啟用 AVX-512 的建置中，Threat 與 FT 的加總會在 FT 輸出轉換中以 SIMD 一併完成；其他建置則在轉換之前逐元素相加。
在 12288 全寬 Threat 下，搜尋時每個執行緒的累加器與快取約為 28 MiB。
12288 的棋子 FT 展開後最多佔用約 1.8 GB，全寬 Threat 則額外使用約 2.66 GB 的權重空間。
12288 的全寬 Threat 需要 64-bit 環境。

```sh
cargo run --release -p xtask -- build --edition layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 --profile production
cargo build --release -p tools --bin eval_sfens --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072
cargo clippy -p rshogi-core --all-targets --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 -- -D warnings
```

Cargo 的 edition feature 名稱是在 preset 名稱前加上 `edition-`。
若要直接指定組成元件，請停用預設 feature，並啟用符合模型 FT 寬度的 `layerstacks-dense-concat-<FT寬度>x16x64`
以及 `mode-specific`、`layerstack-arch`、符合模型 FT 的 `ft-halfka_hm_merged` 或 `ft-halfka_merged`。
含 Threat 的模型請加上 `nnue-threat`，部分寬度的模型則需再補上對應的 `threat-width-*`。
直接指定組成元件的方式適用於直接建置 rshogi-core。由於各 crate 之間傳遞 feature 的方式不同，建置 tools 與 rshogi-usi 時請使用上述的 edition feature。
4096 / 6144 / 8192 / 12288 的內部維度 feature `layerstacks-<FT寬度>x15x64` 為 DenseConcat 專用。
`threat-width-3072` 專用於 6144、`threat-width-2816` 專用於 8192 的固定 DenseConcat edition，且與其他部分寬度 feature 互斥。

標頭含有 `PSQT=` 的模型，請在符合 FT 寬度與 Threat 寬度的 edition 上
加上 `nnue-psqt` 進行建置（例如：`cargo build --release -p rshogi-usi --no-default-features
--features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none,rshogi-core/nnue-psqt`）。
EffectBucket 與 `prepacked-nnue` 的組合在建置時會被拒絕。

### FT 寬度 1024 / 1536 與 Threat 512

xtask preset 為 `layerstacks-dense-concat-<FT>-<FT寬度>x16x64-<後綴>`。請選擇符合模型的 FT 與 ThreatProfile ID 的後綴。

| 後綴 | ThreatProfile ID | Threat 維數 | `halfka_hm_merged` | `halfka_merged` |
|---|---|---|---|---|
| `threat512` | 0 | 216,720 | ✓ | — |
| `threat512_symdedup` | 4 | 216,720 | ✓ | — |
| `threat512_center_symdedup` | 5 | 216,720 | ✓ | — |
| `threat512_compact_symdedup` | 6 | 198,288 | ✓ | ✓ |
| `threat512_compact_direct` | 7 | 198,288 | ✓ | ✓ |

即使維數相同，ID 不同的模型之間也不能共用權重。ID 6 會依玉的位置對 Threat 的格子做左右鏡射，ID 7 則不鏡射。

CPU 指令在建置時決定。請只執行符合目標 CPU 的命令。同一 edition 的輸出路徑相同，如需保留兩份，請先重新命名首個輸出檔案。

```bash
ed=layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512_compact_direct
# AVX2
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo xtask build --edition "$ed" --profile production
# AVX-512 VNNI
RUSTFLAGS="-C target-cpu=x86-64-v4 -C target-feature=+avx512vnni" cargo xtask build --edition "$ed" --profile production
```

## xtask 的 WebAssembly target

可指定 `--target wasm32-wasip1` 或 `--target wasm32-unknown-unknown`。
省略時會執行原本的原生（native）建置。請事先以 `rustup target add <target>` 新增對應的 target。

```sh
cargo xtask build --edition universal --target wasm32-wasip1 --profile dev
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --target wasm32-unknown-unknown
```

建置產物會從 `target/<target>/<profile>/rshogi-usi.wasm`（dev 對應 debug）
放置到 `engines/rshogi-usi-<edition>[+features]--<target>.wasm`。
若有指定 `CARGO_TARGET_DIR`，來源路徑則位於其底下；相對路徑以 workspace root 為基準。
也可在 manifest 的選用欄位 `target` 與 `list-binaries` 的 EDITION 欄中確認 target。
原本的原生放置檔名與舊版 manifest 的讀取方式維持不變。

WASM 建置會拒絕非空的 `RUSTFLAGS`、`CARGO_ENCODED_RUSTFLAGS`、`CARGO_BUILD_RUSTFLAGS`。
為避免混入主機端的 `target-cpu=native` 等設定，請取消設定（unset）這些環境變數，並將 WASM 專用的設定移至
`CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS` 或 `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS`。
空的全域 flags 會從建置子行程中移除，而 target 專用 flags 則會原封不動傳給 Cargo。
此檢查僅針對環境變數，不會檢查使用者端 Cargo config 中的 `build.rustflags` 等設定。
SIMD128 可透過 target 專用 flags 中的 `-C target-feature=+simd128` / `-C target-feature=-simd128` 切換。
在支援 Relaxed SIMD 的環境中，若要使用針對 7 位元輸入的 NNUE 內積指令，
請在 target 專用 flags 中指定 `-C target-feature=+simd128,+relaxed-simd`。
不支援這些指令的環境無法載入含有這些指令的模組。若需同時支援兩種環境，
請將一般 SIMD128 版本另存為不同的檔案，並在載入前檢查是否支援 Relaxed SIMD。
相同 edition、額外 features 與 target 的建置產物，即使 SIMD flags 不同也會互相覆寫。
manifest 不會保存完整的 rustflags 紀錄。

`--features wasm-threads` 僅可在 WASM target 下指定。這只是用來啟用 core 多執行緒路徑的
建置選項，並不提供 WASI 上的平行搜尋或瀏覽器的執行緒池初始化。
`wasm32-unknown-unknown` 建置產物也不保證可直接嵌入瀏覽器，需另外在執行環境端進行整合。
在 WASI 上確認 `MaterialLevel=1` 的啟動狀況時，可使用 `scripts/run_wasi.mjs`。

## fixed edition 的 WebAssembly 建置

在 WASI 上，可透過 `node scripts/check_fixed_wasm.mjs` 驗證 5 種 FT 的 fixed
`1536x15x32-none` edition 在 SIMD128 開啟／關閉下共 10 種組態。
此腳本會將 edition feature 傳給 `cargo build -p rshogi-usi --target wasm32-wasip1 --no-default-features`
並實際進行連結，再對每個建置產物執行 USI startup smoke 測試，
過程中不經過 xtask。事前準備、單一 FT 的重新驗證與 target directory，請
參閱 [scripts 的操作步驟](../scripts/README.md#fixed-edition-の-wasi-起動検証)。

此 smoke 測試僅涵蓋在 Material 評估下執行至 `usi` / `isready` 為止。
NNUE loader、forward、搜尋的正確性，以及瀏覽器端的嵌入相容性皆需另行驗證。

## 未來預計新增項目（本文件尚未支援的項目）

預計於其他 Issue 中新增：

- `cargo xtask verify <binary>`：對現有二進位檔執行 USI smoke（usi/isready/readyok）的
  自動驗證。待決定 preset → 建議 NNUE 模型的對應政策後著手實作（Tier 2）。
- `cargo xtask clean --stale`：列出／刪除舊的二進位檔（具破壞性操作，附有使用者確認提示）。
- preset → 模型對照表／SPSA 調校後二進位檔的維運文件。

## 相關文件

- [`engines/README.md`](../engines/README.md)（二進位檔保存方針）
- [`docs/nnue-supported-architectures.md`](nnue-supported-architectures.zh-TW.md)（NNUE 架構一覽）
- [`docs/nnue-architecture-detection.md`](nnue-architecture-detection.zh-TW.md)（自動偵測邏輯）
