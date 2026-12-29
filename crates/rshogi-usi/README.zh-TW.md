<!-- i18n-source: 5cf83508deb6a4d126fd223cdd9ff16e316e6898 -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi-usi

rshogi 引擎的 USI（Universal Shogi Interface）協定實作。

## 功能特色

- **完整支援 USI 協定** - 相容於 ShogiGUI、Shogidokoro 等 GUI 應用程式
- **NNUE 評估** - 使用神經網路進行高品質的局面評估
- **可設定選項** - 執行緒數量、雜湊表大小、時間管理參數
- **跨平台** - 可在 Windows、macOS 與 Linux 上執行

## 安裝

```bash
cargo install rshogi-usi
```

或從原始碼建置：

```bash
cargo build --release -p rshogi-usi
```

## 使用方式

直接執行引擎：

```bash
rshogi-usi
```

引擎會以 USI 模式啟動，等待來自 stdin 的指令。

`rshogi-usi --source-version` 不會啟動 USI，而是以單行輸出建置所用原始碼的版本 `source-version <版本>` 後結束。
`book_mine tree` 會以此確認其他機器的搜尋結果是否在相同條件下產生。

- 版本主體是由引擎原始碼（`crates/rshogi-core`、`crates/rshogi-book`、`crates/rshogi-usi`、根目錄的 `Cargo.toml`、`Cargo.lock`）在 HEAD 的 git tree / blob ID 彙整而成的 ID。僅修改 tools 或 docs 的 commit 不會改變此值
- 若上述原始碼有尚未 commit 的變更（已追蹤的檔案），會加上 `-dirty`
- 在已啟用的 feature 中，除了已確認不會改變搜尋與評估結果的項目外，其餘會依名稱順序附在 `+` 後方（判定邏輯位於 `crates/rshogi-core/build/result_features.rs` 與 `crates/rshogi-usi/build/source_version.rs`，新增的 feature 預設會被附加）
- 若找不到 git、git 執行失敗（例如遭 `safe.directory` 拒絕等），或並非在 git 工作樹的最上層建置，則為 `unknown`
- 針對 CPU 的最佳化（target-cpu、SIMD、build profile）不包含在版本中

搜尋期間收到 `isready` 時，不會停止搜尋，而是直接回傳 `readyok`。清除 TT / EvalHash 以及準備模型與開局庫，會在待機狀態下收到 `isready` 時進行。請依照 USI 規格，先停止搜尋再傳送 `setoption`，接著透過 `isready` 套用設定。

### 時間分配的診斷日誌

設定環境變數 `RUST_LOG=rshogi_core::search::time=trace` 時，會將時間分配與逐層加深搜尋的診斷資訊輸出至 stderr。預設為停用，且不會輸出至 USI 的 stdout。

```bash
RUST_LOG=rshogi_core::search::time=trace rshogi-usi 2> time-trace.log
```

`event=init` 會顯示輸入的計時資訊、選項，以及初始參考時間（`optimum_ms`）與上限（`maximum_ms`）。
`iteration_start` / `iteration_end` 為主執行緒迭代的開始與結束，`iteration_ms` 為該次迭代花費的時間，`aborted` 表示中斷，`main_nodes` 為主執行緒的累積節點數。
`score_raw` 為內部評估單位，不一定與 USI 的 score cp 採用相同尺度。
在中斷的迭代中，`best_move` / `score_raw` 包含尚未確定的數值，不一定與最終的 `bestmove` 一致。

`factors` 會顯示評估值下滑（`falling_eval`）、最佳棋步的穩定性（`stability`）、前一次的穩定性（`previous_stability`）、縮短率（`reduction`），以及依變更次數計算的延長率（`instability`）。
`evaluation_reference` 會以內部單位輸出該次迭代的最佳值，以及用於計算評估值下滑的前一手平均值與過去迭代值。
在首次搜尋時，前一手平均值為尚未設定的哨兵值，此時評估值下滑的係數可能會達到上限。
`iteration_budget` 的 `target_ms` 為校正後的目標時間，`nodes_effort` 為最佳棋步累積節點比率的 100000 倍。在用盡讀秒的情況下不使用校正係數，因此不會輸出 `factors`。

`deadline_request` 為排定結束期限的請求，`reason` 分為超過目標（`target`）、超過上限（`maximum`）、節點集中（`nodes_effort`）與 ponderhit 後的結束請求（`ponderhit`）。
`deadline` 的 `deadline_ms` 為捨入後的預定結束時間，`stop` 則為依據該期限或迭代邊界門檻等條件所做的停止判定。
stop 請求會記錄為 `reason=external`；在內建的分析工作階段中，分析預算用盡也會歸類於此原因。
同一個請求可能會在多個判定點記錄。
若請求發生在 ponder 期間，不會立即建立期限，而是等到 hit 後再行排定。超過目標與上限，並不代表一定會在同一時間點立即停止。

`elapsed_ms` 與 `deadline_ms` 皆從 go 開始起算，`effective_elapsed_ms` 則是從 ponderhit 之後（hit 之前則從 go 開始）起算。
在一般的 go 指令中，兩者的基準相同。日誌僅記錄時間管理的判定，並不會將發現將死等所有原因所造成的搜尋結束逐一分類。由於日誌輸出時間也會計入搜尋時間，請勿以啟用診斷功能的執行結果作為速度比較的依據。

### 設定局面 (`position`)

使用 `position startpos [moves ...]` 或 `position sfen <SFEN> [moves ...]` 來設定局面。
系統會驗證 SFEN 的結構、棋子庫存，以及整個棋步序列的語法與合法性，唯有全部通過驗證時，才會更新局面與對局歷史。
若偵測到無效的 SFEN、棋步語法、移動、升變、打入、使己方玉將暴露於將軍下的棋步或打步詰等情況，會輸出 `info string Error parsing position: ...` 至標準輸出，並保留前一個正常的局面、歷史紀錄與 ponder 用的局面指令，繼續接收下一個指令。
SFEN 的手數須為正整數，省略時預設為 1。棋步結尾若有多餘字元也會視為錯誤。
詰將棋等情境中沒有玉將或棋子較少的 SFEN 也會受理。每一方的玉將數量須為 0〜1 枚，同一方有多枚玉將的 SFEN 會被拒絕。驗證棋步時，若無己方玉將，則不套用解除將軍、玉將移動與牽制（pin）的限制；若無對方玉將，則不套用打步詰的限制。
棋子走法、升變、持駒、二步、棋子無處可走的限制，以及禁止吃掉實際存在的對方玉將等規則仍會維持。
即使輸入當下，未輪到下棋的一方其玉將正被將軍也會受理，並在每步下完後將實際的將軍狀態記入歷史紀錄。
會造成將軍的步兵打入，僅在存在能同時解除包含既有將軍在內所有將軍的合法應手時才會受理。

有限過手權（pass rights）的擴充格式為 `position startpos [passrights <先手> <後手>] [moves ...]`，亦可指定於 `sfen` 之後。明確指定時，兩者數值各為 0〜15，且必須同時提供。
若 `PassRights` 已啟用，省略此參數時會使用 `InitialPassCount`；若未啟用，驗證後不會套用該數值。
`moves` 中的 `pass` / `0000` 僅在過手權已啟用、仍有剩餘次數，且輪到下棋的一方未被將軍時才會受理。

### USI 選項

| 選項 | 說明 | 預設值 |
|--------|-------------|---------|
| `Threads` | 搜尋執行緒數（`go nodes N` 會限制所有執行緒合計的搜尋節點數） | 1 |
| `NumaPolicy` | `none` / `auto`。`auto` 僅在 Linux 環境下可用 CPU 橫跨 2 個以上 NUMA node 時，依 CPU 數量比例將搜尋執行緒分配至各 node 並固定於該 node 的 CPU 集合，同時在每個 node 各保留一份 NNUE 權重複本。由於複本配置於各行程的私有 heap，會額外消耗「權重大小 × node 數」的記憶體；即使行程間將權重放在共享記憶體中，這部分的消耗也不會減少。置換表、EvalHash 以及執行緒間共享的歷史資料仍照常共用同一份。置換表會在 isready（變更 `USI_Hash` 或 `Threads` 後）時清空，並依執行緒數比例劃分區間，分別配置於各 node 的記憶體中。當只有 1 個 node 或在非 Linux 環境下，行為與 `none` 相同，並以 `info string` 輸出原因。複本會在 isready 時（變更評估函數或 Threads 後）重新建立。若建立複本失敗，會輸出原因並退回與 `none` 相同的行為，並保持停用直到再次傳送 `setoption name NumaPolicy value auto`。由於各複本的數值相同，評估值與 `none` 並無差異 | none |
| `USI_Hash` | 雜湊表大小（MB） | 256 |
| `EvalHash` | 評估雜湊表大小（MiB，0 表示空表） | 256 |
| `UseEvalHash` | 是否使用評估雜湊表（設為 false 時亦會略過配置 `EvalHash` 表） | false |
| `EvalHashLargePages` | 嘗試為 EvalHash 配置 Large Pages（設為 false 時使用一般 Vec 配置） | true |
| `NetworkDelay` | 網路延遲補償（ms） | 0 |
| `NetworkDelay2` | 不確定情況下的額外延遲 | 0 |
| `NodesTime` | 非 0 時將 1 ms 計為 N 個搜尋節點，依節點數管理用時（基本用時、讀秒、加秒）。同一局面、同一用時下的著法不受機器速度與負載影響（單執行緒、清空置換表時）。節點預算依一局中第一次 `go` 的時間建立，之後不再使用 GUI 傳送的剩餘時間（`usinewgame` 與變更此值時重建）。此值應遠小於實際 NPS ÷ 1000，否則會在 GUI 的計時中逾時。`go movetime` 也依節點數計算（在 `movetime` × N 個節點時停止）。`go ponder` 的搜尋與定跡著法不扣除剩餘量，也不加秒。每 512 個節點進行一次停止判斷，且不使用 `GameMateThreads` 的將死搜尋。請勿與對局工具的 `--nps-scaling`（會重複修正計時）及 `USI_Ponder` 同時使用 | 0 |
| `SoftStopVotePct` | 非 0 時，在多執行緒的計時搜尋中，各執行緒依自己最佳著法的穩定度判斷是否達到目標用時，達到的執行緒數不少於全部的該百分比（無條件進位）時停止（50 為過半數）。主執行緒也計為一票，依最大用時截止仍只由主執行緒判斷。沒有進行搜尋的輔助執行緒時（如單執行緒）、`go ponder`、`go rtime` 與讀秒用盡的局面仍只由主執行緒判斷。僅限原生版本。0 為只由主執行緒判斷 | 0 |
| `EvalFile` | NNUE 模型路徑 | `eval/nn.bin` |
| `LS_BUCKET_MODE` | LayerStacks 的外部 routing 設定。`progresskpabs`、`progresskpabsq16`、`kingrank9` | 未設定 |
| `LS_PROGRESS_BUCKETS` | 進行度 routing 的 bucket 數。1〜64，0 為未設定 | 0 |
| `LS_PROGRESS_COEFF` | 進行度係數的檔案路徑 | 未設定 |
| `SPSAParamsFile` | 搜尋與 net 的 SPSA 參數值檔案（`.params`）。設為 `<auto>` 時，會讀取與執行檔同資料夾中的 `spsa.params`。優先順序高於建置時內嵌的值（[建置指南](../../docs/build.zh-TW.md#內嵌-spsa-數值)）。在啟用 `fixed-search-params` 的建置中，搜尋參數值無法變更 | `<auto>` |
| `SPSA_*` | 用於調整搜尋常數。在已內嵌數值的建置中不會宣告此選項（但仍可透過 `setoption` 指定；在啟用 [`fixed-search-params`](../../docs/build.zh-TW.md#固定搜尋參數以提升速度fixed-search-params) 的建置中，與內嵌值不同的指定不會生效） | 各常數的預設值 |
| `SPSA_NET_*` | 由 `--spsa-net-spec` 宣告的 LayerStacks net 係數差值。在已內嵌數值的建置中不會宣告此選項 | 0 |
| `TreeSamplePpm` | 僅在使用 `--features search-tree-sample` 建置時宣告。對搜尋樹中實際計算過靜態評估的局面取樣的機率（百萬分率，0〜1000000）。只取樣安靜的局面：未被將軍、至少有一手安靜的合法著手、且沒有 SEE 為正的吃子和 SEE 不小於 0 的升變。0 表示不取樣。只對一般搜尋取樣，`go mate` 和定跡著手不取樣。一次 `go` 最多保留 524,288 個樣本，超出的部分從搜尋後半段的局面開始捨棄；1 億節點的搜尋建議不超過 16000 左右。只有搜尋的 main 執行緒會取樣 | 0 |
| `TreeSampleOut` | 儲存取樣局面的資料夾。每個程序新建自己的 `tree-sample-<pid>-<檔案建立時刻>.psv` 寫入，達到 256 MiB 後關閉並換用新檔案（多台機器寫入同一個資料夾也不會寫到同一個檔案）。PSV（40 位元組）中的評估值是取樣時由所用評估函數計算的靜態評估值（引擎內部單位，以行棋方為視角；0 表示沒有評估值，因此恰好為 0 的局面寫為 1）。著手、勝負皆為 0。用於訓練的評估值請用 [rescore_psv](../tools/docs/rescore_psv.md) 重新加上。每次 `go` 會在 `bestmove` 之前輸出 `info string tree_sample written=… drawn=… accepted=… dropped_full=…`，`dropped_full` 不為 0 表示 `TreeSamplePpm` 過高。寫入失敗時輸出警告並捨棄樣本，檔案還原到最後一次成功的位置；還原也失敗時會輸出警告並不再寫入，需要檢查檔案末端。可以指定 NFS、sshfs 等掛載路徑，但寫入卡住時 `bestmove` 和 `stop` 也會卡住（寫到本機、再另行傳輸已關閉的檔案較安全）。`TreeSamplePpm` 為 0 或 `TreeSampleOut` 未設定時不取樣 | 未設定 |
| `TreeSampleSeed` | 取樣的亂數種子。每次 `go` 使用不同的序列。0 表示依程序由時刻和 pid 決定；非 0 時，依相同順序對相同局面做靜態評估會取到相同的局面（平行搜尋或依時間停止的搜尋中評估順序會變） | 0 |
| `MateHashMB` | `go mate`（df-pn）的置換表大小（MB） | 64 |
| `MateThreads` | `go mate` 求解單一局面時使用的執行緒數，所有執行緒共用置換表。前 1 萬個節點以單一執行緒求解，若未得出結果才切換為平行處理（簡單局面不受影響）。設為 2 以上時能加快困難題目的求解速度（8 執行緒約快 2〜3 倍），但搜尋節點數將不再具決定性 | 1 |
| `GameMateThreads` | 一般對局中用於將死搜尋的最大執行緒數。設為 0 表示停用。僅限原生版 | 0 |
| `MateShortest` | `go mate` 求取走法順序的方式。`Off`（一般：快速檢查是否可將死，所得走法不一定為最短）、`Tsume`（最短將死路線（詰將棋規則）：不計入無用合駒，同手數時避免留有剩餘持駒）、`All`（最短將死路線（所有應手）：將所有合駒皆視為守方應手計入）、`Estimate`（作意推估：不證明最短，快速推估詰將棋規則下的解題走法）。詳情請見下方的「將死搜尋」。各模式對將死與無強制將死的判定皆相同，但求取最短將死路線會花費相應的額外時間 | Off |
| `MateRecapturableFutile` | 當 `MateShortest` 為 `Tsume` 或 `Estimate` 時，即使守方能夠將吃掉合駒的棋子吃回，只要不延長將死手數，該合駒也視為無用合駒。詳情請見下方的「最短將死路線」 | false |
| `MateMode` | `go mate` 的搜尋方式。`Speed`（速度優先，適合多數為無強制將死的叫殺（詰めろ）判定：置換表僅比對完全一致的局面，也不預估子節點的初始值）、`Power`（解題能力優先：透過證明駒與反證駒將結果沿用至持駒不同的局面，依局面預估子節點 pn/dn 的初始值，並以 WPNS 計算攻方局面的 dn。在可將死、長手數與高難度題目中能減少節點數，也能以較小的置換表解出更多題目，但單一節點開銷較高，且在判定無強制將死時節點數會增加） | Power |
| `DeclarationThreads` | `go declaration` 的執行緒數。僅限原生版（以下名稱中含 `Declaration` 的選項亦同） | 1 |
| `GameDeclarationThreads` | 一般對局中用於入玉宣言搜尋的最大執行緒數。設為 0 表示停用 | 0 |
| `DeclarationHashMB` | 入玉宣言搜尋的置換表與證明記錄使用的記憶體概略用量（MB）。為所有執行緒的合計，與 `USI_Hash` 分開配置。不包含搜尋歷史表（每執行緒約 90 MB）。增加 `DeclarationThreads` 時請一併增大 | 256 |
| `DeclarationEvalFile` | 僅供入玉宣言搜尋使用的 NNUE 模型路徑。留空時使用 `EvalFile` 的評估函數 | 空 |
| `DeclarationFvScale` | `DeclarationEvalFile` 評估函數的 FV_SCALE。0 表示自動判定。不使用主搜尋的 `FV_SCALE` | 0 |

`PassRights` / `InitialPassCount` / `PassMoveBonus` / `PassRightValueEarly` / `PassRightValueLate` 用於設定可選的有限過手權規則。所有建置版本的局面處理與棋步產生皆支援此規則，且 `PassMoveBonus` 始終生效。只有在建置引擎時啟用 `search-pass-rules` feature（預設停用，在 `cargo xtask build` 的 preset 中亦為停用），搜尋才會加入過手權評估項（`PassRightValueEarly` / `PassRightValueLate`）並在 null-move 剪枝中使用 PASS。若未啟用該 feature，開啟 `PassRights` 時引擎會輸出一則提示訊息。

`SPSA_NET_*` 選項會在下一次執行 `isready`、`usinewgame` 或 `go` 時從模型重新載入並套用。因此在執行上述任一指令前變更多個選項，只會觸發一次重新載入。

透過 tatara 的 `--bucket-mode spec --bucket-spec <axes>` 輸出的 LayerStacks 網路，指定給 `EvalFile` 後會依據網路內的 `ls_bucket=` 選擇 bucket。
軸以 `+` 分隔，可指定 1〜3 個，最左邊為最高位。各軸 bucket 數的乘積上限為 64（含 PSQT 時上限為 32），且必須與網路內儲存的輸出 bucket 數一致。
例如 `ls_bucket=handmajor4+ownking:2/3/7+oppking:2/3/7` 為 64 個。
請將 `LS_BUCKET_MODE`、`LS_PROGRESS_BUCKETS`、`LS_PROGRESS_COEFF` 保持未設定。
若其中任一項設有值，`isready` 會發生錯誤。
對於不含 `ls_bucket=` 的 LayerStacks 網路，請透過 USI 選項指定訓練時的 routing 設定。

### 固定選項的檔案 (`engine_options.txt`)

將 `engine_options.txt` 放置在與執行檔相同的資料夾中，每次收到 `isready` 時都會讀取此檔案，並套用且固定其中記載的選項。
這項功能是為了在將評估函數與其設定一併發布時，無須在 GUI 中手動設定也能正確載入。

```text
# 以「名稱 值」、「名稱=值」，或與 usi 回應相同的「option name 名稱 type 型別 default 值」格式撰寫
EvalFile eval/nn.bin
FV_SCALE=14
LS_BUCKET_MODE progresskpabsq16
```

- 已固定的選項不會受後續的 `setoption` 影響（會輸出 `info string ... setoption ignored`）。此檔案的優先順序始終高於 GUI 設定。若固定了 `SPSA_*`，也不會被 `SPSAParamsFile` 或 `spsa.params` 覆蓋。已內嵌數值的建置雖然不會在 `usi` 中宣告 `SPSA_*` / `SPSA_NET_*`，但仍可透過此檔案固定。在啟用 `fixed-search-params` 的建置中，與內嵌值不同的 `SPSA_*` 不會生效，並會輸出警告（`SPSA_NET_*` 仍可固定）。
- 修改檔案中的選項值後，會在下一次 `isready` 時生效。即使刪除該行或整個檔案，固定狀態仍會維持至引擎重新啟動。
- 若同一名稱出現在多行，會採用最後一行。選項值不符合 `usi` 所宣告型別或範圍的行，會發出警告並略過（也不會固定）。
- `EvalFile` / `DeclarationEvalFile` / `LS_PROGRESS_COEFF` / `SPSAParamsFile` / `BookDir` / `BookExploreFile` 的相對路徑，會以 `engine_options.txt` 所在的資料夾為基準解析（`BookFile` 則照常以 `BookDir` 為基準）。
- 名稱不區分大小寫。無法辨識的名稱或無法解析的行也會輸出 `info string Warning` 後略過。使用 `=` 時可撰寫如 `Skill Level=10` 這類包含空白的名稱。空行及以 `#`、`//` 開頭的行會被忽略。
- `engine_options.txt` 會從執行檔所在的資料夾讀取，不受 GUI 設定的目前工作資料夾影響。
- 在對局或 SPRT 工具中執行時也會讀取此檔案，且優先順序高於工具傳送的 `setoption`。由於這會導致條件指紋或輸入保護無法反映實際設定，使用 `book_mine` / `book_extend` / `book_rescore` / `rescore_psv` / `spsa` 以及 `gensfen`（外部引擎）時，若引擎執行檔旁存在此檔案，便會發生錯誤而停止。

## 一般對局中的輔助將死搜尋

當 `Threads=2`、`GameMateThreads=1` 時，在有計時的一般搜尋中，只要存在合法的將軍候選棋步，最多會分配 1 個執行緒給將死搜尋，並至少保留 1 個執行緒給一般搜尋。在 `Threads=1` 時不會啟動。將死搜尋會使用 `MateMode` 與 `MateHashMB`，不要求最短將死路線；`MateThreads` 與 `MateShortest` 僅適用於原本的 `go mate`。

驗證對手的所有合法應手時，會納入對局歷史與 `MaxMovesToDraw` 上限（512 手的對局請設為 `512`）；若在時限內得出結果便回傳將死棋步，若來不及完成驗證或遭中斷，則回傳一般搜尋的結果。執行緒分配會在開始搜尋棋步時決定，殘留在佇列中的舊將死結果不會反映到下一次搜尋所下的棋步。此功能用於有計時限制的對局，在 `ponder`、固定深度或固定節點、MultiPV 以及 Try 規則下不會啟動。預設值為 `0`。

## 將死搜尋 (`go mate`)

使用 df-pn 將死搜尋回應 USI 規格的 `go mate`。此回應不同於一般搜尋（`bestmove`）。

```text
go mate <毫秒>      # 有時間限制
go mate infinite      # 持續至 stop（僅輸入 go mate 或設為 0 毫秒亦同）
```

| 回應 | 意義 |
|------|------|
| `checkmate <棋步序列>` | 輪到下棋的一方連續將軍並將死的走法順序（USI 格式，以空白分隔）。不一定是最短將死路線（在最短將死路線模式下為解題走法） |
| `checkmate nomate` | 無強制將死（攻方棋步全為將軍，守方則納入包含合駒、不升變在內的所有應手來判定） |
| `checkmate timeout` | 無法判定（達到時間限制或收到 `stop`、達到搜尋深度上限 2048 手（wasm 為 1024 手），或將死走法順序還原失敗）。並不代表無強制將死 |
| `checkmate notimplemented` | 無法處理的局面（守方（未輪到下棋的一方）沒有玉將，或未輪到下棋的一方正被將軍） |

- 求解目標為「從給定局面出發，輪到下棋的一方能否將死對手」。不檢視 `position ... moves ...` 的走法順序（對局歷史），搜尋過程中回到相同局面的走法（包含連續將軍造成的千日手）一律視為攻方失敗。
- 即使輪到下棋的一方正被將軍，也會從解除將軍同時反將軍的棋步開始求解。
- 構成打步詰的步兵打入不可作為攻方的棋步。
- 沒有攻方玉將的局面（詰將棋）也能求解。詰將棋中將剩餘棋子歸為守方持駒的慣例，請寫入 SFEN 的守方持駒中。
- 局面是否相同會透過 64bit 雜湊鍵判定。
- 約每隔 1 秒輸出一次 `info time <ms> nodes <n> nps <nps>`。
- 若要判定「叫殺（詰めろ）」，請傳送將行棋權交給對手的局面（反轉 SFEN 中標示輪到哪一方的欄位）。當輪到下棋的一方正被將軍時，無法反轉行棋權，請由呼叫端先行排除。

### 最短將死路線 (`MateShortest`)

透過 `setoption name MateShortest value <Off|Tsume|All|Estimate>` 選擇 `checkmate <棋步序列>` 回傳走法順序的求取方式。

| 值 | 名稱 | 走法順序 |
|---|---|---|
| `Off`（預設） | 一般 | 快速檢查是否能將死。走法順序不一定是最短將死路線 |
| `Tsume` | 最短將死路線（詰將棋規則） | 證明可以將死後，依照詰將棋規則求取解題走法（見下文） |
| `All` | 最短將死路線（全部應手） | 證明可以將死後，將包含合駒在內的所有應手都計入守方手數，求取最短將死路線。不比較剩餘持駒 |
| `Estimate` | 作意推估 | 證明可以將死後，以與 `Tsume` 相同的無用合駒計算方式推估解題走法（見下文）。不一定是最短將死路線 |

在最短將死路線模式（`Tsume` / `All`）下，攻方會連續將軍並以最少手數將死，守方則選擇能拖延最久才被將死的應手。
`Tsume` 還會進一步套用以下規則：

- 無用合駒不計入守方的手數。所謂無用合駒，是指當發動將軍的棋子吃掉該合駒（包含打入與中合）後，守方無法吃回該棋子，且將被吃的棋子歸還至守方持駒後的局面，其將死手數小於或等於守方改以非打入應手逃脫時的將死手數（若無則為 0）的合駒。僅多插入吃合駒這 2 手的合駒屬於無用合駒；被吃掉後能使將死手數變長的合駒，則計為有效合駒；守方能夠吃回該棋子的合駒，預設也計為有效合駒（可透過下述 `MateRecapturableFutile` 變更）。移動合駒不視為無用合駒。走法順序的最後局面中，可能只剩下守方的無用合駒。
- 將 `MateRecapturableFutile` 設為 `true`（預設 `false`）後，即使守方能夠吃回吃掉合駒的棋子，只要將被吃的棋子歸還至守方持駒後的局面（守方的吃回也計入應手）的將死手數，小於或等於守方改以非打入應手逃脫時的將死手數，該合駒也視為無用合駒。因吃回而使將死手數變長的合駒，以及守方沒有非打入應手時能夠吃回的合駒，仍計為有效合駒。此設定用於配合不計入僅多出 2 手之合駒的作品手數。
- 若守方有多種手數相同的應手，會選擇使攻方在將死時沒有剩餘持駒的應手（攻方也會從最短的將軍棋步中選擇不留剩餘持駒的走法順序）。

`Estimate`（作意推估）會對 `Tsume` 用來證明最短性（手數縮短 2 手即無法將死）的搜尋，設定每手節點數預算（10 萬節點）並於用盡時提前中止。攻方會在預算內盡可能選擇能縮短手數的將軍，守方則選擇在預算內即使嘗試縮短仍能拖延最久的應手。對於長手數作品，速度比 `Tsume` 快上好幾個數量級，多數情況下會得到相同的走法順序，但不保證是正解。若攻方未能將將死手數縮至最短，結果會比正解長；若守方選到實際上會更快被將死的應手，結果則會比正解短。置換表（`MateHashMB`）較小時較容易失準。不比較剩餘持駒。

`Tsume` 內部也會先執行作意推估，再證明在該手數下可以將死，且縮短 2 手便無法將死（若推估失準，則照常每次縮短 2 手進行證明）。無論推估結果如何，最終輸出皆為最短將死路線。

`Tsume` / `All` / `Estimate` 皆適用以下規則：

- 不回報餘詰與變同（僅回傳其中一種走法順序）。`Tsume` 走法順序的餘詰、非限定與變同，可用 `mate_bench` 的 `--check-work` 檢查（[使用方式](../tools/docs/mate_bench.md)）。
- 若在求得走法順序前達到時間限制或收到 `stop`，便回傳 `checkmate timeout`（`Tsume` 的無用合駒判定與剩餘持駒比較也會持續執行直到算完為止）。
- 在求取走法順序的階段中，用於證明最短性的搜尋（例如 `Tsume` 證明縮短 2 手即無法將死），以及推估階段（`Estimate` 與 `Tsume` 中途的推估）用來縮短將死手數的搜尋，會使用 `MateThreads` 指定的執行緒數求解；挑選走法順序的搜尋則以 1 個執行緒求解。

## 入玉宣言搜尋 (`go declaration`)

證明手番方無論對手如何應對都能達成入玉宣言勝（或將死）的搜尋。
與只檢查連續將軍的 `go mate` 不同，它也會搜尋非將軍的棋步，尋找直到宣言為止的走法。僅限原生版。

```text
go declaration <毫秒>        # 有時間限制
go declaration infinite      # 持續至 stop（僅輸入 go declaration 或設為 0 毫秒亦同）
```

| 回應 | 意義 |
|------|------|
| `declaration <走法順序>` | 已證明。走法為 USI 格式，以空格分隔；以宣言結束時最後為 `win`，以將死結束時最後為將死的棋步。不一定最短 |
| `declaration notfound` | 查遍進攻候選仍未能證明。並不證明沒有宣言勝。因千日手或 `MaxMovesToDraw` 手數而已經終局的局面也會回傳此結果 |
| `declaration timeout` | 在時間限制或 `stop` 之前未能證明 |
| `declaration notimplemented` | 不支援的規則或局面（`EnteringKingRule` 不是點數法、雙方的玉不齊全、非手番方正遭將軍、啟用了 PASS 權） |

- 進攻棋步以評估函數的搜尋篩選候選，對手的棋步則檢查所有合法手。回傳的走法已透過另行走訪所證明的勝法加以確認。
  局面的同一性以 64bit 雜湊鍵判定。
- 由於使用評估函數，請先完成 `isready` 再送出。
- 宣言條件依循 `EnteringKingRule`，手數上限依循 `MaxMovesToDraw`。`position ... moves ...` 中的走法用於避免千日手。
- 使用多個執行緒時，同一局面的結果與走法不一定每次相同。
- 約每 1 秒輸出一次 `info time <ms> nodes <n> nps <nps>`。

### 一般對局中的宣言搜尋

將 `GameDeclarationThreads` 設為 1 以上時，在有計時的對局中，僅在接近宣言的局面下從 `Threads` 中最多分配該數量的執行緒給宣言搜尋。
一般搜尋至少保留 1 個執行緒，因此 `Threads=1` 時不會啟動。可與 `GameMateThreads` 併用，執行緒不足時優先分配給將死搜尋。

啟動條件為：手番方的玉在敵陣內、敵陣內己方棋子達 8 枚以上、點數差距在 5 點以內，且上一手搜尋的評估值顯示優勢在 1500 以上。
若在時限內完成證明，便停止一般搜尋並下出該棋步，同時輸出 `info string game declaration verified: ...`。未能證明時則下一般搜尋的棋步。
已證明的勝法在之後的棋步中也會沿用。請以 `startpos` 或手數為 1 的 `sfen` 送出 `position`，並附上全部棋步
（若從中途局面開始，便無法計算千日手，因此不會啟動）。在 `ponder`、固定深度、固定節點、`NodesTime` 以及 MultiPV 下不會啟動。

### 專用評估函數

指定 `DeclarationEvalFile` 後，僅入玉宣言搜尋使用另一個評估函數。一般搜尋的評估值不變。

- 僅限所用建置能夠讀取的結構。無法讀取時 `isready` 會報錯。
- 對於 LayerStacks 評估函數，`LS_BUCKET_MODE` 等 bucket 設定與主搜尋共用。設定不相符時 `isready` 會報錯。

## 記憶體配置診斷

使用 `cargo build --profile production -p rshogi-usi --features allocation-stats` 建置（若使用特化版引擎，請一併指定慣用的 edition features）。每次實際搜尋在輸出任何 `bestmove` 之前，都會印出五行 `info string allocation_events`（當新的 `go` 取代前一次搜尋並抑制其 `bestmove` 時亦同）。此功能預設為停用。可選相依套件 `tracking-allocator` 在 `System` 之上提供安全的回呼 API，其包裝層會附加配置中繼資料，並透過配置新記憶體、複製內容與釋放舊記憶體來處理重新配置。進行效能計時請使用一般建置版本：診斷建置除了增加計數器的額外負擔外，也會改變配置器的行為。

回報區間從進入 `Search::go` 前一刻開始，至其返回後結束，並涵蓋輔助搜尋；不包含模型載入、`position`、USI 層的執行緒建立、診斷輸出以及 `bestmove` 格式化。命中開局庫時不會進入此區間，也不會產生記憶體配置報告。

| 階段 | 記憶體配置呼叫位置 |
|-------|-----------------------|
| `Setup` | 主執行緒在巢狀作用域之外的 `Search::go`，包含最終結果彙整 |
| `Iteration` | 主執行緒與輔助執行緒的逐層加深搜尋、根節點清單初始化及迭代記錄作業 |
| `Tree` | 主執行緒與輔助執行緒的根節點搜尋及其子孫節點，包含根節點／PV 記錄作業 |
| `Output` | 公開 PV 驗證／複製、USI info 回呼，以及最終資訊彙整 |
| `Other` | 區間內行程中任何未歸屬作用域的工作，包含輔助執行緒準備作業與並行協定輸入 |

`allocated` 與 `deallocated` 計算的是回呼事件次數，而非個別的 `System` API 操作次數。歸零配置會產生一次配置事件；重新配置則會針對完整的新大小產生一次配置事件與一次釋放事件。`object_bytes` 累計的是請求的物件大小（不含包裝層中繼資料），並非存活記憶體用量或淨成長量。這些事件數無法直接與底層配置器操作次數相比。追蹤自程式進入點開始；在啟用追蹤前所配置的記憶體，其釋放操作不會被回報。分類依據每次呼叫當下的階段決定，因此釋放可能發生在與配置不同的階段。計數器為整個行程共用，輔助執行緒會各自設定作用域；若同一行程內同時執行多個搜尋，統計結果將會重疊。繞過 Rust 全域配置器的原生 OS 記憶體配置不列入計算。core 功能僅提供作用域與計數器，函式庫使用者必須自行安裝記錄用配置器。進行比較時，請在相同模型、選項與執行緒數下比較固定深度搜尋，並將冷啟動與熱啟動的搜尋分開保留。

## TT 的分頁配置顯示

分頁配置資訊會輸出在 `info string` 後方 JSON 的 `message` 中。在 Windows 的 TT 上，若透過 `MEM_LARGE_PAGES` 配置成功，會顯示 `Large Pages are used.`；若嘗試配置後退回一般分頁，則顯示 `Large Pages were attempted; fell back to regular pages (<reason>).`。Windows 上的首次顯示發生在初次 `isready` 套用設定之後、`readyok` 之前。

在 Linux/Android 上，若 `MADV_HUGEPAGE` 請求成功，會顯示 `Huge-page hint requested; actual page backing is managed by the OS.`。提示請求並不保證實際會使用 huge-page backing。之後僅在分頁配置類型變更時才會顯示；若同屬退回類型而僅有原因變更，則略過不顯示。從附帶提示的配置切回一般分頁時，會顯示 `The TT now uses regular pages.`。

core 的 `uses_large_pages()` / `Search::tt_uses_large_pages()` 僅代表 Windows 上明確配置的結果。Linux/Android 的提示請求是否成功，可透過 `huge_page_hint_requested()` / `Search::tt_huge_page_hint_requested()` 確認。

EvalHash 也採用相同格式，在 Windows 上會顯示 `EvalHash: Large Pages are used.` 或 `EvalHash: Large Pages were attempted; fell back to regular pages (<reason>).`，在 Linux/Android 上則為 `EvalHash: Huge-page hint requested; actual page backing is managed by the OS.`。在回報分頁配置之後，若切換為未附帶提示或 Large Pages 請求的一般分頁，會顯示 `EvalHash: Regular pages are used.`。當 `EvalHash=0` 使表為空時，則略過不顯示。

`EvalHashLargePages=false` 與 `true` 可在同一個二進位檔中切換。在 Windows 上，若從一開始即設為 `EvalHashLargePages=false`，就不會嘗試配置 Large Pages，而是直接使用一般分頁，且不顯示配置訊息。變更此選項時會以目前已配置的大小重新配置快取，調整大小後仍會保留此設定。初始狀態的 EvalHash 會在首次 `isready` 的 `readyok` 之前配置；若省略 `isready`，則在首次 `go` 之前一刻配置，而 Windows 的分頁配置顯示會自初次 `isready` 起生效。Windows 的 Large Pages 使用非分頁記憶體。在預設大小下，每個行程會嘗試配置 TT 256 MiB 與 EvalHash 256 MiB，常態合計 512 MiB。重新配置 TT 時會在釋放舊 TT 之前先配置新 TT，因此瞬間峰值為舊 TT + 新 TT + EvalHash（預設大小下為 768 MiB）。多行程執行時需要各行程的合計容量。重新配置 EvalHash 時則會先釋放舊表，再配置新表。函式庫的 `EvalHash::new` / `Search::new` / `Search::new_with_eval_hash` 預設使用一般分頁，僅在明確指定時才會請求 Large Pages。`rescore_psv` 等工具的預設行為維持不變。

## mimalloc (`mimalloc`)

`mimalloc` 預設為停用，啟用後會將引擎二進位檔的 global allocator 替換為 [mimalloc](https://github.com/microsoft/mimalloc)。
由於 `libmimalloc-sys` 會建置 C 原始碼，啟用此功能需要 C 編譯器。
`mimalloc` 0.1.52 / `libmimalloc-sys` 0.1.49 預設會建置 mimalloc v3 系列（3.3.2）。

```bash
# 在 preset edition 中加入 mimalloc 並建置
# → 放置於 engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc
```

`--features` 的規格與二進位檔的命名規則，請參閱 [`docs/build.md`](../../docs/build.zh-TW.md)。
若不使用 xtask，請直接透過 cargo 指定。

```bash
cargo build --profile production -p rshogi-usi --no-default-features \
  --features edition-layerstacks-halfka_hm_merged-1536x15x32-none,mimalloc
```

在固定 depth 的搜尋（MultiPV 1 與 3）中，已確認 nodes / score / bestmove / PV 與預設建置一致。在有時間限制的搜尋中，到達的 depth 可能會因速度差異而有所不同。

由於 `allocation-stats` 也會設定 global allocator，因此無法同時指定。
此功能不會變更函式庫（`rshogi-core`）的 allocator。

在 Windows / Ryzen 9 9950X3D2 上，維持同一二進位檔、僅切換 allocator 所進行的 1 執行緒搜尋區間比較（上述版本，4 局面 × 5 秒 × 64 次搜尋，共 4 次）中，NPS 為 +0.20〜+0.42%，cycles/node 為 −0.19〜−0.36%。尚未在多執行緒及其他 OS 上量測。

## 授權條款

GPL-3.0-or-later License

## 參考與影響 / Acknowledgements

本專案參考了將棋引擎 [YaneuraOu](https://github.com/yaneurao/YaneuraOu) 與西洋棋引擎 [Stockfish](https://github.com/official-stockfish/Stockfish)。
雖然在演算法與評估構想上受其影響，但實作與架構皆為獨立設計。
將死搜尋 (`go mate`) 的 df-pn 參考了 [KomoringHeights](https://github.com/komori-n/KomoringHeights) 的設計（子節點的局部展開、TCA、路徑相依的無強制將死處理）。

### TT 寫入診斷 (`tt-write-stats`)

啟用 `--features tt-write-stats` 的診斷建置，會在實際執行搜尋的 `go` 結束時輸出 1 行 `info string tt_write_events`。若因命中開局庫而略過搜尋，則不會輸出。
一般建置會停用此功能。
此輸出會回報使用共用 TT 的所有 worker 在搜尋前後的 `ProbeResult::write` 差值。

- `attempts`: 儲存操作次數。會針對寫入前重新 load 的 slot 進行分類。
- `empty` / `same_key16` / `different_key16`: 空 slot、使用中且短鍵一致、使用中且短鍵不一致。總和為 attempts。
- `payload_accepted` / `payload_retained`: 除了 move 以外的 key/depth/gen/bound/value/eval 採用與保留次數。總和為 attempts。重新採用相同值時也會計入 accepted。
- `same_key16_same_depth_accepted`: 使用中 slot 的短鍵與深度皆相同時的採用次數。
- `move_only_changed` / `unchanged`: 保留 payload 時，move 有變更與未變更的次數。總和為 payload_retained。

由於短鍵為 16bit，無法判別 full key 是否一致或發生碰撞。snapshot 不會同時讀取多個項目。使用 core API 時，請於 writer 停止後再讀取，並以 `since` 比較同一個 TT 的 snapshot。
`clear` / `resize` 不會重設診斷累計值。此外，也無法對不同 TT 的數值計算差值。
無法得知是否遭到並行 writer 覆寫，也無法得知實際保留到最後的 entry 數量。
即使是深度較淺的寫入，也可能因世代、Exact、PV 條件而被採用，因此不可將 retained 單純視為「捨棄較淺的 entry」。
計數使用每個 TT 各自的固定大小 atomic 陣列，共用寫入時會有競爭與額外負擔。
進行速度比較時，請使用停用此 feature 的一般建置。
