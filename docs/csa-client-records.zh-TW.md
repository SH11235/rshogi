<!-- i18n-source: 0987eb79210d4043889fd9cf7ecfac1df6c15bd7 -->
[日本語](csa-client-records.md) | [English](csa-client-records.en.md) | [简体中文](csa-client-records.zh-CN.md) | **繁體中文**

# CSA 用戶端的棋譜、JSONL 與輸出

對應[連線與執行指南](csa-client.zh-TW.md)的紀錄參考。說明設定、輸出格式以及重新連線後的紀錄處理方式。

## `[record]` — 棋譜儲存

```toml
[record]
enabled = true
dir = "./records"
filename_template = "{datetime}_{sente}_vs_{gote}"
save_csa = true   # CSA 格式
save_sfen = true  # SFEN 局面序列（用於產生訓練資料）
save_jsonl = true # 相容於 analyze_selfplay / kifu_player 的 JSONL（在 dir/jsonl/ 中每局 1 個檔案）
# jsonl_out = "./runs/csa-jsonl" # 若要變更 JSONL 儲存位置
live_jsonl = false # 對局中逐手即時附加寫入 JSONL（詳見下文）
```

範本變數：`{datetime}`、`{game_id}`、`{sente}`、`{gote}`

用於檔名的對局 ID 與對局者名稱，會保留 Unicode 的文字、數字、`-`、`_`，其餘字元則替換為 `_`。原始名稱與 ID 會保留在棋譜內。`filename_template` 通用於 CSA / SFEN / JSONL，會在末尾的對局者組合之前，插入根據對局開始時間完整精度、行程 ID 與對局 ID 產生的識別碼。預設格式為 `<datetime>_<識別碼>_<先手名稱>_vs_<後手名稱>`。即使使用自訂範本，也會在末尾補上實際的對局者組合，使檔名能讓後手尚未下棋的紀錄也能被統計。對於僅包含 `_vs_` 而非以實際後手名稱結尾的名稱，也會補上對局者組合。即使是在同一秒開始的同名對局，或不包含日期時間的範本，也能區分各場對局。重新連線時會保留開始時間，即時寫入的 live JSONL 與最終儲存的檔案也會使用相同名稱。不會覆寫既有的已完成檔案，而是回報儲存錯誤。SFEN 僅在該局包含附有評估值的棋步時才會建立檔案。

JSONL 的 `engine_cmd.label_black` / `label_white`、`move.engine`、`result.winner` 會以相同規則使用 CSA 的玩家名稱。`.` 與 `@` 等字元也會保留，僅對檔名進行安全字元替換。空名稱會設為 `unknown`，若雙方標籤相同，則分別加上 ` (black)` / ` (white)` 以在對局內區分。由於同名對局的標籤會包含先後手資訊，統計多場對局時請確認實際的 meta 標籤。

一般的英數字、`-`、`_` 所組成的不同名稱會原樣保留。meta 中的 `source: "csa_client"` 用於區分單局日誌與對局配對日誌。不會改寫過去的 JSONL。在過去的日誌中，meta 可能已將特殊字元替換為 `_`，而 winner 仍為原始名稱，因此在統計包含特殊字元的新舊標籤時，請核對原始 CSA 名稱與勝負的先後手。若標籤在替換後發生衝突，則無法唯一還原出原始名稱。

`analyze_selfplay` 會以單局為單位統計 CSA 的單局檔案。沒有 `source` 欄位的過去日誌，會依據既有 `engine_cmd.note` 中的 CSA client 識別字串來判別；若有明確的 `source` 欄位則優先採用。若舊日誌中經過替換的先後手標籤發生衝突，則拒絕統計。由於 CSA 並非交換先後手的獨立配對，無論是否指定 `--allow-partial`，`--sprt` 都會被拒絕。`floodgate_record` 在與過去日誌核對時會將名稱正規化，因此含有不同特殊字元的名稱可能會成為相同的統計鍵；若要依據 JSONL 內的原始標籤區分，請多加留意。

將 `live_jsonl = true` 啟用後，會在對局中將已確定的棋步逐手附加寫入 JSONL 檔案（與 `save_jsonl` 相同路徑）。只要預先以 `kifu_player --tournament-dir <dir>/jsonl --live` 開啟，就能**以逐手且附帶評估值的方式即時觀戰己方引擎進行中的對局**（不經由 wdoor，因此延遲更低）。正在附加寫入的檔案不包含 result 行，讀取端會將其視為進行中的對局（勝負未定）。終局時則會如常替換為完整內容（包含 result 行）。附加寫入失敗時僅會輸出警告，對局仍會繼續。若 `save_jsonl = false` 則此設定無效。

### JSONL 的統計

JSONL 供本機分析使用，不會傳送至伺服器。為了保留無法從 CSA 的 `T<秒>` 還原的毫秒級耗時，以及 `nodes` / `nps` / `seldepth`，預設會進行儲存。可透過 `--jsonl-out DIR` 或 `record.jsonl_out` 變更輸出位置。設定 `record.save_jsonl = false` 可僅停用 JSONL，設定 `record.enabled = false` 則會停用所有紀錄。

```bash
cargo run -p tools --release --bin analyze_selfplay -- records/jsonl/*.jsonl
cargo run -p tools --release --bin analyze_selfplay -- --json records/jsonl/*.jsonl
```

每場對局會寫入 1 個 JSONL 檔案，多場對局則透過上述 glob 一次統計。結構描述與 selfplay 相同，包含 `meta` / `move` / `result` 3 種類型。`meta.game_id` 會保留對局 ID。`move.eval` 包含 `score_cp` / `score_mate` / `depth` / `seldepth` / `nodes` / `time_ms` / `nps` / `pv`。無法取得輪到對手下時的 `eval`，而時間資訊 `engine_timing` 僅記錄己方引擎的值。在對局之間從設定檔重新載入的選項，會記錄於套用後開始的對局 meta 中。變更前的對局與過去的 JSONL 不會被改寫。

由於無法從 CSA 取得對手的二進位檔路徑與 USI 選項，`path_black` / `path_white` 的對手側會記錄為 `remote:<player_name>`。用於統計的 `label_*` 與 `winner` 則遵循上述標籤規則。

### 重新連線時的棋譜延續

若對局中斷線並透過 `Reconnect_Token` 恢復連線，`csa_client` 會從對局開始局面重播（replay）斷線前累積在記憶體中的棋步，並與重新傳送的 `Game_Summary` 目前局面（棋盤、持駒、輪到誰下）以及 `Reconnect_State` 的 `Current_Turn` 進行核對。若結果一致，便會承接開始時間以及既有的棋步與搜尋資訊，即使中途經過重新連線，仍會將 `.csa` / `.sfen` / `.jsonl` 以每局 1 個檔案的完整連續紀錄儲存。檔名中的 `{datetime}` 也會維持最初的對局開始時間不變。

若局面或 game ID、對局者、己方所屬的先手或後手不一致，則會輸出 `[REC] resume 局面不一致` 的警告，並僅將 resume 局面之後的內容作為片段儲存。此時所有格式的檔名末尾都會加上 `_reconnect_fragment`，且 CSA 檔案中也會記錄 `RECONNECT_FRAGMENT` 註解與不一致的原因。`kifu_publish` 會依據此末尾標記排除片段。由於 `floodgate_record` 不會自動排除片段，統計整體對局戰績時，請僅將完整連續紀錄收集至另一個輸入目錄中。

## 輸出

### 日誌

```
[2026-03-28T12:00:00.123Z INFO] CSA対局クライアント起動
[2026-03-28T12:00:00.456Z INFO] [CSA] ログイン成功: rshogi_v1
[2026-03-28T12:00:30.789Z INFO] [CSA] 対局開始: START:game123
[2026-03-28T12:10:15.012Z INFO] 対局 #1 結果: Win | 通算: 1勝 0敗 0分
```

使用 `--log-level debug` 會顯示 CSA 通訊與 USI 傳送內容，使用 `trace` 則還會顯示包含搜尋 info 在內的 USI 接收內容。

### 棋譜檔案

依每局對局儲存在 `records/` 目錄中：

- `20260328_120030_<識別碼>_rshogi_v1_vs_opponent.csa` — CSA 格式（附帶評估值註解）
- `20260328_120030_<識別碼>_rshogi_v1_vs_opponent.sfen` — SFEN 局面序列（以 Tab 分隔：SFEN、棋步、評估值）

CSA 格式的排列順序與 wdoor (Floodgate) 的公開棋譜相同。依序為棋步行 → `T<秒>` 行 →
`'** <先手視角評估值> <pv>` 行（註解對應前一手棋步），並於末尾寫入終局行
（終局指令、`'summary:<原因>:<先手名稱> <win|lose|draw>:<後手名稱> <win|lose|draw>`、
`'$END_TIME:YYYY/MM/DD HH:MM:SS`）。只有己方引擎下的棋步會包含評估值與主要變例，
對手的棋步不會有 `'**` 行（對局中無法收到對手的評估值）。若要公開包含雙方對局者評估值的棋譜，
請使用 [kifu_publish](../crates/tools/docs/kifu_publish.md) 的 `wdoor` 匯入 wdoor 版本。

- `$START_TIME` / `'$END_TIME:` 無論執行機器的時區為何，一律以 JST 寫入（CSA 的時間沒有
  時區標記，棋譜伺服器會以 JST 解讀）。檔案名稱的 `{datetime}` 與 JSONL 的
  `timestamp` 則維持本地時間。
- 基本時間以 `$TIME_LIMIT:HH:MM+SS`（基本時間的時:分 + 讀秒的秒數）寫入，Fischer 加秒則
  與 wdoor 相同，寫入 `'Increment:<秒>` 註解中。基本時間未滿 1 分鐘的零頭會無條件捨去。
- 評估值僅採用 score 與 PV 位於同一行的最後一筆主要 info（省略 `multipv` 或為 `multipv 1`）。
  若之後出現只有 score 或只有 PV 的主要行則不予採用。depth、nodes、time 等亦僅使用所採用該行的值。
  會確認 PV 的第一手與實際棋步相符，且從實際下棋前的局面起所有棋步皆為合法。
  若某條 PV 從對手前一手下棋前的局面起也全部合法，因無法判別其屬於哪個局面的主要變例，故不附加評估值。
  對局開始且對手尚未下棋時，會省略此項額外檢查。若因無歷史紀錄的重新連線等情況導致前一個局面不明，則不對以打入開頭的 PV 附加評估值。
  遇到無法解讀為棋步的語彙（`win`、`resign`、`rep_draw` 等）時，會從該處往後截斷，並檢查剩餘的 1 手以上棋步。
  若能解讀為棋步但途中出現不合法棋步，則不截斷，直接省略整筆評估。
  不輸出主要變例的引擎，或回傳與最後一條主要變例不同棋步的引擎，將不會附加評估值。
  CSA 棋譜、JSONL 的評估值與棋步事件的搜尋資訊皆套用相同條件。
  過程中的 `SearchInfo` 事件會保留各項目的最後觀測值。
- 勝負結果由 `'summary:` 行記錄。凡是已分出勝負的對局皆必定寫入。

舊版的 `csa_client` 會將評估值以 `'* <評估值> <pv>` 寫在棋步**之前**，
且不寫入 `'summary:` / `'$END_TIME:`。`kifu_player` 等讀取端皆支援這兩種格式。

#### 終局理由的記錄

伺服器在最終結果（`#WIN` / `#LOSE` / `#DRAW` / `#CENSORED` / `#CHUDAN`）之前傳送的理由行，
會記錄至 JSONL 的 `result.reason` 與 CSA 的終局行中。

| 伺服器的理由行 | JSONL `reason` | CSA 的終局指令 | `'summary:` 的理由 |
|---|---|---|---|
| `#RESIGN` | `resign` | `%TORYO` | `toryo` |
| `#TIME_UP` | `time_up` | `%TIME_UP` | `time up` |
| `#ILLEGAL_MOVE` | `illegal_move` | 無 | `illegal move` |
| `#JISHOGI` + `#WIN` / `#LOSE`（入玉宣言成立） | `win_declaration` | `%KACHI` | `kachi` |
| `#JISHOGI` + `#DRAW` | `jishogi` | `%JISHOGI` | `jishogi` |
| `#OUTE_SENNICHITE` | `oute_sennichite` | 無 | `oute_sennichite` |
| `#SENNICHITE` | `sennichite` | `%SENNICHITE` | `sennichite` |
| `#MAX_MOVES` | `max_moves` | `%MAX_MOVES` | `max_moves` |
| `#ABNORMAL`（對手斷線等） | `abnormal` | `%CHUDAN` | `abnormal` |
| 未知的理由行 + `#WIN` / `#LOSE` | `abnormal` | `%CHUDAN` | `abnormal` |
| `#CHUDAN` | `interrupted` | `%CHUDAN` | （不寫入） |
| 無理由行的 `#WIN` / `#LOSE` | `win` / `lose` | `%TORYO` | `toryo` |
| 無理由行的 `#DRAW` | `sennichite` | `%SENNICHITE` | `sennichite` |

- 犯規判負與連續將軍造成的千日手，與 wdoor 的實際格式相同，不寫入 `%` 指令，直接以 `'summary:` 結尾。
- 若在己方棋步的回傳尚未收到前便已終局（己方犯規棋步、超時判負後才送達的棋步），由於該手
  未被伺服器受理，故不寫入 CSA / SFEN / JSONL 的棋步中。若為犯規判負，則在
  CSA 中以 `'ILLEGAL_MOVE(<棋步>)` 註解保留。
- 若己方傳送 `%TORYO` / `%KACHI` 後未收到伺服器結果即斷線，JSONL 會記錄已傳送的
  指令（`resign` / `win_declaration`），但因勝負尚未確定，CSA 僅以 `%CHUDAN`
  結尾（不寫入 `%TORYO` / `%KACHI`，亦不寫入 `'summary:`）。凡是勝負未定的對局，不論理由
  皆採相同處理。
- 對局中與伺服器斷線的對局不記錄終局理由，CSA 僅寫到最後一手棋步即結束。
- `'summary:` 的理由與 wdoor 實際棋譜（2026 年 6～7 月約 2.4 萬局）中出現的 9 種表記（`toryo` /
  `time up` / `sennichite` / `kachi` / `abnormal` / `illegal move` / `oute_sennichite` /
  `max_moves` / `oute_kaihimore`）一致。`oute_kaihimore`（未解除將軍）在
  通訊協定上會以 `#ILLEGAL_MOVE` 傳送而無法區分，故寫為 `illegal move`。`jishogi` 則是
  wdoor 沒有的自訂標籤。

針對內建 CSA 伺服器，也會透過實際 `GameRoom` 與 TCP 連線的整合測試，驗證毫秒、分鐘計時器的下棋通知與 `Time_Unit` 是否一致。對局者的剩餘時間與伺服器的
扣時結果一致，儲存的 CSA V2 棋譜所記錄的消耗時間則維持以秒為單位。

由於接收摘要內文的過程中也會檢查停止請求，即使面對傳送未完成內文的伺服器，仍可透過 Ctrl-C / sink 停止來跳出等待。

JSONL 的未決結果會記為 `outcome: "interrupted"`（中斷）/ `"censored"`（強制終止），
且不附加 `winner`。`reason` 會保留接收到的理由，若記錄為空則使用 outcome。
舊格式的 `draw` + `reason: "interrupted"` / `"censored"` 可判別為未決，但
從僅殘留 `draw` / `max_moves` 的日誌中，無法區分並還原和局與強制終止。

### 儲存失敗時

若現有檔案包含不同內容，或同局的 JSONL 已完成，則不會進行修改。
恢復或確定 live JSONL 時，會檢查對局 ID、開始時間、是否尚未完成，以及是否與現有內容一致。
若存在同名的 `.jsonl.tmp`，亦不會覆寫。請先確認沒有其他儲存作業仍在進行，再將
殘留的暫存檔移開備份，並確認已儲存的棋譜。

### 先後手各自的總基本時間

會依先後手分別讀取 `Game_Summary` 的 `Time+` / `Time-`，並在傳給引擎的 `go btime ... wtime ...`
中各自傳入對應的剩餘時間。JSONL 的 `meta.settings.btime` 為先手的初始基本時間（ms），
當總基本時間、讀秒、加秒等計時設定在先後手之間不同時所新增的 `wtime`，則為後手的初始基本時間（ms）。
即使僅有讀秒或加秒不同，仍會新增 `wtime`，但它並非用來表示後手的讀秒或加秒。
`byoyomi` / `binc` 沿用先手的值。若無 `wtime`，則表示先後手相同。
CSA 的 `$TIME_LIMIT` 表示先手的計時設定，若雙方計時不同，則會在
`'Time+:Total_Time_Ms:...,Byoyomi_Ms:...,Increment_Ms:...` 與
`'Time-:Total_Time_Ms:...,Byoyomi_Ms:...,Increment_Ms:...` 註解中以毫秒保留雙方的值。
先後手相同時的記錄格式維持不變。
