<!-- i18n-source: bb249d649137440055ed2b03d524ca509bf1fa28 -->
[日本語](analysis-session.md) | [English](analysis-session.en.md) | [简体中文](analysis-session.zh-CN.md) | **繁體中文**

# 記憶體內的局面分析工作階段

`rshogi_core::search::AnalysisSession` 以不同於一般對局 `Search::go` 的生命週期來保存搜尋狀態。
搜尋設定在建立工作階段時固定，繼續執行時只需傳入額外預算。要分析的局面與 MultiPV 可透過 `set_position` 變更。

```rust,no_run
use rshogi_core::{position::Position, search::{AnalysisBudget, AnalysisSession, Search, SearchInfo}};
let mut position = Position::new();
position.set_hirate();
let mut search = Search::new_with_eval_hash(128, 16);
search.set_num_threads(4);
let mut session = AnalysisSession::new(search, position, 3)?;
let first = session.prepare(AnalysisBudget::Time(10_000))?;
// 先將 first 公開給 host 後再呼叫 run。可從其他執行緒透過 first.pause() 停止。
let finished = session.run(&first, Some(|info: &SearchInfo| println!("{}", info.depth)))?;
if finished.resumable {
    let next = session.prepare(AnalysisBudget::Time(10_000))?;
    let continued = session.run(&next, None::<fn(&SearchInfo)>)?;
    assert_eq!(continued.total_nodes, finished.total_nodes + continued.result.nodes);
}
# Ok::<(), rshogi_core::search::AnalysisError>(())
```

- 請在對外公開執行之前呼叫 `prepare`。該呼叫回傳後送出的停止請求不會被 `run` 清除。
- `pause` 僅負責受理請求，停止是否完成須透過 `run` 的回傳來確認。`run` 會在所有 helper 都結束後才回傳。
- 舊的控制代碼無法停止新的執行。來自其他工作階段的控制代碼或已消耗的執行也會被拒絕。
- 支援 `Unlimited`、指定額外毫秒數的 `Time`，以及所有 worker 合計的額外 `Nodes`。`Depth` 則是依絕對深度設定的開發與驗證用上限。
- 節點預算會在每次停止檢查時共享各 worker 的增量。由於檢查間隔與平行停止的關係，實際消耗量不會完全相符，可能會超出預算。
- 各 worker 會從自身已完成的深度 + 1 繼續搜尋。被中斷疊代的根節點結果會還原至前一次完成時的狀態，但 TT 與歷史紀錄會保留。
- 顯示與最終結果皆以 main 為基準。分析時不使用一般對局的 best-thread 選取或最終 info 的重新輸出。
- 若未完成新的疊代，就不會重新發出 info。前一次的結果透過 `AnalysisFinished.result` 回傳，本次與累積的消耗量則透過專用欄位回傳。
- `worker_depths` 依邏輯 ID 順序記錄執行前／後的完成深度。main 為 ID 0。可供除錯時確認各 helper 之間的深度差異。
- 變更評估函數、係數或評估設定會使工作階段失效。禁止並行執行模型設定與搜尋（既有全域評估狀態的互斥契約）。
- 目標局面與 MultiPV 可透過 `set_position` 變更。由於會保留 TT、評估快取與歷史紀錄，在相近局面之間來回切換時，先前算出的評估值與棋步順序仍可發揮作用。接近根節點的棋步歷史 `low_ply_history` 會在首次執行時照常初始化。無法接續前一個局面繼續搜尋，前一個局面的停止控制代碼不會影響下一次 `prepare` 之後的執行，且執行 ID 會接續遞增編號。若評估函數已變更，則會清空 TT、評估快取與歷史紀錄。發生 `RunFailed` 後便不再受理呼叫，請改用新的 `Search` 重新建立工作階段。由於 TT 的鍵僅包含局面本身，以根節點輪到誰下為基準的和局分數與距離和局的手數，會維持前一個局面的條件（與對局中棋步推進後仍繼續沿用 TT 的處理方式相同）。
- 若需變更其他設定，請建立新的工作階段。`into_search` 會捨棄保存的狀態並回傳搜尋器。新的工作階段會清除先前的 TT、評估快取與歷史紀錄。
- native 端的搜尋或回呼若發生 panic，會停止 helper 並以 `RunFailed` 狀態使工作階段失效。Wasm 端的 abort 無法在 Rust 端復原，因此由 host 銷毀 Worker 群組。

## Wasm 的停止控制

`AnalysisRunHandle::control_address()` 是專用 `AtomicU32` 的位元組位址。共用 memory 的 host 透過
`Atomics.compareExchange(view, index, runId, runId | 1)` 執行停止。
僅靠一般的 Worker 訊息無法在同步搜尋期間處理停止請求。

此位址僅在控制代碼存活期間有效。釋放後不可再使用快取的 view 或位址。
記憶體擴充後必須重新建立 view。請比對應用程式的 session ID 與 run ID，以捨棄過期的 cancel。
不可在非共用建置中顯示支援協作式停止或 resume。

Wasm helper 不使用實體執行緒的 TLS，而是從對應邏輯 worker ID 的所屬 slot 取得 Box，
並在結束時歸還。搜尋期間不會持有 slot 的 Mutex。

此 API 不包含將檢查點儲存至檔案與從檔案還原的功能。
