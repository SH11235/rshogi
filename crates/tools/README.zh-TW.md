<!-- i18n-source: 04cb61f6d9e838387b2d328e3cc2c119b1af3497 -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi 工具

本目錄提供用於將棋引擎對局評估、訓練資料產生與處理、效能量測以及開局庫維護的各式工具。

| 想做的事 | 入口 |
|---|---|
| 將附帶紀錄的研究筆記匯出檔，匯入紀錄冊與登錄用的樹 | [book_mine master app-import](docs/book_mine.md#master-app-import-で研究ノートの読みを取り込む) |
| 依紀錄冊中前兩順位棋步的差距，找出單方的單一路線區間（設有掃描上限） | [book_mine master one-way](docs/book_mine.md#master-one-way-台帳から一本道の区間を探す) |
| 依到達權重順序列出樹中與 main 數值相近的候選棋步，並輸出指定先手與後手各自的候選棋步的重新搜尋佇列。在僅追蹤部分對手應手的局面中，會讓未追蹤的子節點繼承剩餘權重 | [book_mine master close-alternatives](docs/book_mine.md#master-close-alternatives-木の-main-に値が近い候補手を探す) |
| 指定內建 NNUE 的 `--fv-scale` 和分桶方式，重新評分或預處理訓練資料 | [rescore_psv](docs/rescore_psv.md) / [preprocess_psv](docs/preprocess_psv.md) |
| 輸出在 qsearch 中局面發生變化的訓練資料列 mask 與末端局面 | [preprocess_psv](docs/preprocess_psv.md) |
| 產生與處理訓練資料 | [gensfen](docs/gensfen.md) / [如何選擇資料處理方式](docs/pack_tools.md) |
| 接續棋譜下完 1 局 | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| 透過對局比較引擎 | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| 從 GUI 或指令稿呼叫工具（透過 JSON 與檔案處理參數定義、僅參數驗證、進度與停止請求） | [從其他程式呼叫工具](docs/job-interface.md) |
| 驗證搜尋結果是否一致（透過 `--strict` 判定 nodes、score、PV、bestmove 以及未完成與缺漏） | [compare_nodes](docs/compare_nodes.md) |
| 量測搜尋速度與 DL 推論列數 | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| 量測 DL 策略與價值的一致率，並檢查與訓練 PSV 的重複情形 | [dl_accuracy（ONNX Runtime 指定方式與執行範例）](docs/dl_accuracy.md) |
| 使用 SPSA 調整搜尋常數（亦支援透過 `--remote-worker` 將對局交由多台機器的 worker 執行，以及透過 `--verify-resume` 核對 run-dir 複本） | [spsa](docs/spsa.md) / [維運步驟](docs/spsa_runbook.md) |
| 以筆數與少量 ID 樣本彙整自我對局（先後手交換配對，也可用 `--unpaired` 指定單局）中離開開局庫後的第一個局面，以及未獲勝方在中途取得優勢的局面（`--chance-cp`），並產生樹的佇列資料列與為既有樹補充不足走法的更新列 | [book_mine tree seeds](docs/book_mine.md#tree-seeds-自己対局から次に読む根を作る) |
| 共享紀錄冊以平行搜尋樹（可透過 `--skip-gap` 省略短搜尋差距已明確局面的正式搜尋；排除紀錄冊中短搜尋標記於條件與標籤間不一致的資料列；可透過 `--threads` 指定 worker 的搜尋執行緒數；可透過 `opts.extend` 從第 1 順位棋步延伸超過層級上限的後續走法，並以 FORCE 重新延伸最多 `opts.extend_rounds` 次；可透過 `opts.settle_rounds` 僅針對傳播後的路線追加搜尋〔開始 settle 後會停止預先搜尋〕；以原始設定共享所有搜尋條件，並可針對每棵樹指定 `opts.multipv` / `opts.nodes` 與 `require_condition`；支援執行期間批次附加寫入紀錄冊〔設有檢查記憶體上限，統計並排除無效列及與後續數值衝突的列，同時讓既有的同值列也繼承預先搜尋標記；可透過 `--imported-journal` 將匯入的資料列寫入與引擎搜尋結果不同的檔案〕；匯出尚無搜尋結果的需求局面〔`--pending-secs`〕；具計算量上限的任意預先搜尋；透過 `--speculate-at` 依正在搜尋的局面中途之上位棋步先行搜尋子節點；透過 `--speculate-priority` 將該預先搜尋優先分配給高優先度的樹；並附帶停止統計） | [book_mine tree serve](docs/book_mine.md#常駐) |
| 匯入其他紀錄冊的搜尋結果（單次可匯入多份紀錄冊，可透過 `--offsets` 從上次位置接續，並透過 `--exclude-readings` 排除指定的搜尋結果） | [book_mine tree import-journal](docs/book_mine.md#別の台帳の読みの取り込み) |
| 加入佇列前先僅以紀錄冊建構樹，統計可從紀錄冊組出的局面數與接下來需搜尋的局面數（可透過 `--fingerprint` 依執行搜尋的機器條件區分） | [book_mine tree estimate](docs/book_mine.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) |
| 檢查多台機器的剩餘量、截止前可搜尋量，以及尚未開始之樹的價值與重複情形，並輸出未完成樹的重新評分（`--rerank-table` / `--rerank-out`；將已受理列中同一 `group` 的樹統一為最小的 priority；以相同標準為 `--add` 的新樹評分並輸出至 `<prefix>_rerank-add.jsonl`；必須提供各目標 own 的 walk 表；來源資料依層級最多循序讀取 16 次；更新列不可與 hold 或計畫輸出並用；透過 `--rerank-tiers` 套用含 id、分類與目前 priority 層級的表格來決定 priority 與 group；若樹存在更名移轉的複本〔相同根與相同 own〕，則不解除其 hold）、NOT_READY 的接續候選（`--not-ready-out` / `--not-ready-table`；透過 `--not-ready-sent` 排除前一次剛送出的 id；若同時輸出計畫與接續且出現相同 id，則於輸出前發生錯誤）、以預計送出列取代受理紀錄後（包含 NOT_READY 的接續）每棵樹的累積區帶（`--band-per-tree`）、各 group 在截止前預計能搜尋完畢的評估表（`--group-table`），以及 hold 候選與移轉、新增、走法補加的計畫（`<prefix>_plan.tsv` 與各機器專用 JSONL；能否容納於該機器係依 priority 區帶的量判定；移轉目標透過整機比例 `--move-max-ratio` 與區帶搜尋完成時間 `--move-band-factor`〔預設啟用〕設定上限；無進度紀錄的機器會將已受理的樹計為尚未開始；各區帶搜尋完成時間為 `<prefix>_bands.tsv`；可透過 `--balance-priority`/`--balance-hours` 平衡緊急區帶的負荷不均）（原本送往來源機器的走法補加會隨樹一併移轉；僅將權重已確定的 own 終止點標記為 reach-low） | [book_mine tree queue-review](docs/book_mine.md#tree-queue-review-台ごとの残りと未着手の木を点検する) |
| 借用外部開局庫的樹並以自己的搜尋結果賦值（僅有唯一棋步之離開開局庫後的第一個局面與確認點會連結至子節點進行搜尋。main 會依整體來源資料重新傳播後的數值選定，nodes 亦對齊匯流後的最佳棋步。若離開開局庫後的第一個局面會回到未完成局面，其搜尋結果也會暫緩登錄） | [book_mine borrow](docs/book_mine.md#borrow-大きい定跡の木を借りる) |
| 將樹的搜尋結果與紀錄冊核對，附上包含匯流在內的數值來源後登錄至來源資料（可在 serve 運作期間執行；混合多種搜尋條件的樹會逐棋步寫入 `cond`；可透過 `--skip-keys <FILE>` 排除指定局面；針對因翻轉鍵匯流而停止的每棵樹獨立找出需排除的局面〔`--auto-skip-flip-jobs <N>`，預設 4〕，剩餘問題〔因多棵樹組合而停止的部分〕則從全部樹的局面中平行縮小範圍〔僅在無法通過時才對樹的組合與局面執行 ddmin〕並附加寫入 `--auto-skip-flip <OUT>`；可透過 `--replace-curated` 一併替換 curated 局面的 main；可指定即使差距達 `--alt-gap` 以上，仍將樹中已往後搜尋的棋步〔`--bench-expanded`〕以及直接搜尋的棋步與無法確認後續的棋步〔`--bench-single`〕保留於 bench；將可升變的角行、飛車、步兵的不升變從 main 與 alt 轉為 record，並從樹的棋步中移除；為 `--single-enqueue-out` 的資料列加上 `--walk-table` 的追蹤權重與下限 `--single-min-weight`，並透過 `--single-priority-band` 依權重區帶設定 priority） | [book_mine tree register](docs/book_mine.md#定跡の元データへの登録) |
| 從根目錄下收集已搜尋完畢之樹的輸出位置，將已登錄、未完成、id 前綴、僅有層級 0、包含已排除搜尋結果本身（key、nodes、sec 全數一致）的樹，以及與已登錄的樹或先前候選內容相同的複本輸出為附帶判定的表格，並將其餘項目整理為供 `tree register` 使用的清單 | [book_mine tree inventory](docs/book_mine.md#tree-inventory-登録していない読み終わった木の一覧) |
| 檢查已完成之樹的延伸路線與傳播後最佳棋步的差異，以及從實戰棋步出發的最佳走法順序 | [book_mine tree lines](docs/book_mine.md#tree-lines-延長線と実戦手の打ち切り理由) |
| 在派發前於機器上快速確認 book_mine 的棋步產生與局面更新是否正常運作（藉此辨識以該 CPU 不支援的指令建置的程式） | [book_mine self-check](docs/book_mine.md#self-check) |
| 部署前統計因對局的開局庫選項而不會使用開局庫的局面，以及回到先前局面時仍可能被選中的開局庫棋步 | [book_option_check](docs/book_option_check.md) |
| 顯示多個 serve 的進度、單一 engine 與全部 worker 的 NPS、NOT_READY 的結束筆數、各世代深度、依先後手去除重複後的 DONE 實績所計算出的剩餘量，以及距離 idle 的時間 | [book_mine tree status](docs/book_mine.md#tree-status-複数の台の進みと-idle-までの時間) |
| 檢查開局庫 13 欄來源資料、搜尋條件、數值來源、schema 詞彙與合法棋步，並確認 main 與 alt 中不含可升變的角行、飛車、步兵的不升變 | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| 在來源資料中新增或替換資料列（支援 curated 全欄替換，以及透過 `--line` 依走法建立固定 main） | [book_mine master add](docs/book_mine.md#master-add-元データへの行の追加と置換) |
| 依延續手數將序盤的 main 替換分為 hold 與 replace，並優先保留指定鍵（`--continuation`、`--hold-keys`、`--deep-opp-freq`、`--deep-min-games`）。另可輸出 hold 延續不足而中斷的分支局面清單（`--cuts-out`），以及以這些局面為根的樹的佇列資料列（`--cuts-enqueue-out`，並可透過 `--cuts-exclude-queue` 依既有佇列排除） | [book_mine master hold-early](docs/book_mine.md#master-hold-early-序盤の-main-の替わりを保留に戻す) |
| 從搜尋日誌中依與首位數值的平均差，產生新增與更新候選及報告（可透過 `--alt-gap` 指定替代棋步的分差；於有變更的既有資料列之註記中附加記錄） | [book_mine master add-reads](docs/book_mine.md#master-add-reads-読みから追加候補を作る) |
| 從來源資料匯出開局庫、預設集，以及條件與搜尋深度的註釋（平行執行來源資料的局面檢查與 tree 紀錄冊的解析與驗證，失敗時還原既有輸出） | [book_mine master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) |
| 檢查開局庫的來源資料（可透過 `RAYON_NUM_THREADS` 指定局面檢查的執行緒數） | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| 依關注路線合併來源資料與 DONE 的樹，產生供檢視器使用的附傳播值開局庫 | [book_mine master line-db](docs/book_mine.md#master-line-db-注目の線を辿る定跡) |
| 從去除手數的 SFEN 排序開局庫出發，追蹤己方最佳棋步與後續仍有開局庫棋步的對手應手，將抵達離開開局庫後的第一個局面且數值達指定值以上的路線，轉為含變化的 UTF-8 KIF。若要一併包含對手未展開的應手，請指定 `--include-unexpanded-replies` | [book_mine master kif-tree](docs/book_mine.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す) |
| 去除匯流與循環，將要匯入研究筆記的開局庫樹擷取為附帶候選棋步、評估值、條件與出處的 JSON | [book_mine master slice](docs/book_mine.md#master-slice-で注目の線を-json-に書き出す) |
| 顯示 2 個開局庫之間局面與棋步的差異 | [book_mine master diff](docs/book_mine.md#master-diff-2-つの定跡の差分) |
| 檢查匯出的開局庫與預設集 | [book_mine master check](docs/book_mine.md#master-check-書き出した定跡とプリセットの検査) |
| 依權重順序排列傳播中斷的局面並去除與既有樹重複的部分以產生佇列的 `--bridge-enqueue-out`，main 的替換，以及在保護舊 main 與 curated 的前提下將不佳的 alt 降級至 bench（後備）、將數值大於 `--bad-eval` 且與基準差距小於 `--demote-line`（預設 100）的後備恢復（`--apply`、`--replace-curated`、`--demote-alts`、`--revive-bench`。降級與恢復使用 `--demote-line 100`，檢查與 main 替換使用 `--line 40`。可透過 `--opp-records` 將對手的 record、透過 `--opp-bench` 將對手的 bench 一併納入傳播，且不對翻轉局面建立邊。可升變的角行、飛車、步兵的不升變會從 main 與 alt 轉為 record，且不會從後備恢復。為 `--single-enqueue-out` 的資料列加上 `--walk-table` 的追蹤權重與下限 `--single-min-weight`，並透過 `--single-priority-band` 依權重區帶設定 priority） | [book_mine master audit](docs/book_mine.md#master-audit-定跡の元データの点検) |
| 假設己方下 main（透過 `--own-alts` 亦可包含 alt）、對手依強對局頻率或大型開局庫的棋步下棋來進行追蹤，輸出己方開始搜尋的局面與權重（透過 `--opp-records` 可輸出強對局到達終止局面及其前 10、20 手時的局數、得分與勝敗欄位） | [book_mine master walk](docs/book_mine.md#master-walk-自分が読み始める局面と重み) |
| 將自建的 main 與外部開局庫的最佳棋步及指定分差內的棋步互相對照，列出開局庫中斷處、數值出處、外部開局庫的後續走法，以及強對局的局數與得分 | [book_mine master compare](docs/book_mine.md#master-compare-自前の定跡と外部定跡の突き合わせ) |
| 檢查對局的缺口與已受理任務的覆蓋範圍，依每局優先度輸出補齊缺口的樹，或從雙方補強實戰路線的樹 | [book_mine master game-gaps](docs/book_mine.md#master-game-gaps-対局の手順と元データの抜け) |
| 核對落敗對局的崩盤處與傳播後的實戰棋步數值，輸出用以補齊至崩盤處缺口的樹 | [book_mine master game-pave](docs/book_mine.md#master-game-pave-負けた局の崩れまでを定跡につなぐ) |
| 從初始局面或指定走法之後交替追蹤先手與後手的 main，匯出中斷的局面與原因、own=bw 的樹的資料列，以及附傳播值的 KIF。循環判定亦包含指定走法過程中的局面 | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| 結合 walk 的終止點、傳播中斷處與回到開局庫的棋步表格，輸出將離開開局庫後的第一個局面分類為有前景、需封堵、過淺、數值出處薄弱的表格與 Markdown 報告，並將 good 以外的這類局面做成樹的計畫（若延續至沒有來源資料列的未決末端，則以該處為根。移動根時會核對離開開局庫後的第一個局面與後續位置的已受理任務。所有章節的局面編號皆表示「第幾手」＝在該局面下接下來要下的棋步編號，輪到先手為奇數、輪到後手為偶數。表格以 `turn` 欄位記錄該局面輪到哪一方下棋，並包含 `move_number` 欄位，若奇偶不符則會發生錯誤。走法核對結果與各該局面的處置顯示於 `path` 與 `enqueue` 欄位。可透過 `--exclude-through` 將經過指定局面、離開開局庫後的第一個局面從待加入佇列的項目中排除） | [book_mine master exit-report](docs/book_mine.md#master-exit-report-版ごとの出口の報告) |
| 針對各候選戰型，在輪到 RAMU 下的指定局面改以指定棋步取代 main 進行追蹤，輸出比較離開開局庫後第一個局面的數值、可信度、強對局實績、經過危險局面的權重，以及分支後對手棋步的表格與 Markdown 報告（報告中的局面編號表示「第幾手」＝在該局面下接下來要下的棋步編號） | [book_mine master opening-report](docs/book_mine.md#master-opening-report-戦型の候補を比べる表) |
| 以與 walk 相同的追蹤方式，比較輪到 RAMU 下的局面中 main 的傳播值與外部開局庫數值，輸出數值不一致局面的表格、Markdown 報告，以及以開局庫中斷處為根的樹的佇列資料列（並附帶與已受理樹的核對） | [book_mine master opp-book-diff](docs/book_mine.md#master-opp-book-diff-外部定跡と食い違う局面) |
| 透過逐層外部排序與已到達鍵的合併，將己方下 main、對手下 main 或 alt 可抵達之離開開局庫後的第一個局面進行分類，並排除與既有樹重複的部分以產生佇列 | [book_mine master exits](docs/book_mine.md#master-exits-元データを辿って出口を列挙する) |
| 縮減 Threat 的寬度，製作速度測試用的 net | [resize_nnue_threat](docs/resize_nnue_threat.md) |
| 重新排列 LayerStacks 的 FT 與 L1 欄 | [permute_nnue_ft](docs/permute_nnue_ft.md) |
| 尋找其他工具 | [依目的分類的所有工具清單](docs/tools-reference.md) |

關於 `tree serve` 啟動時平行處理的執行緒上限與量測日誌，請參閱 [常駐](docs/book_mine.md#常駐)。

`master audit --opp-joins` 會針對可直接抵達來源資料局面的對手合法棋步，將其中已知目標局面數值的棋步納入傳播。詳情請參閱 [audit 的對手匯流棋步](docs/book_mine.md#相手の合流手)。

`master audit --deep-plies N`（N 為 1 以上）在兩手棋步的後續皆有來源資料的 main 延續 N 手以上時，會連同未達門檻線的項目一併納入處理。若無直接鍵，也會以翻轉鍵繼續追蹤。
`master audit` 與 `tree register` 的 `--switch-rule propagated` 不使用門檻線；若 main 與第 1 順位的數值皆來自後續局面，即使差距僅為 1 也會替換 main；若其中一方為直接搜尋結果則不替換，而是將延伸該棋步的樹的資料列輸出至 `--single-enqueue-out`（可透過 `--exclude-queue` 排除已加入佇列的樹）。
`master cycles` 與 `master rejoin` 可透過 `--direct-lookup`，在對局時僅以直接鍵查詢開局庫（不查詢先後手翻轉局面的項目）的前提下傳播數值，且不會在以翻轉鍵匯流的局面停止。未確認的局面數會輸出至標準錯誤，清單則輸出至 `--direct-lookup-table <PATH>`。

`master audit` 與 `master rejoin` 的權重（`--opp-freq`）可透過 `--opp-book <PATH>`，將局數不足的局面以及分配給局數較少棋步的權重，改以大型開局庫的棋步追蹤（與 `master walk --opp-book` 的分配方式相同）。
`master audit` 與 `master hold-early` 透過 `--deep-opp-freq <PATH>` 傳入頻率開局庫時，除了對手的 main 之外，還會追蹤所有達 `--deep-min-games <N>`（預設 3）局以上的應手，並以最短的延續手數進行判定。頻率開局庫在載入時即會排除未達下限的棋步。在 audit 中必須搭配 `--deep-plies`，而明確指定 `--deep-min-games` 時則必須提供頻率開局庫。

後備（bench）的恢復由 `tree register`（套用後備自身的 source 保護）與 `master audit --revive-bench` 執行，`borrow value` 不會進行恢復。匯出時與 record 相同，會以 -30000 保留於 DB 中，並從預設集中排除。

特徵、棋步標籤與共用 ONNX 推論 API 皆使用 [rshogi-dl](../rshogi-dl/README.zh-TW.md)。既有工具的 cp 輸出不會變更。關於 MCTS 的外部引擎連線，請參閱 [rshogi-dl-usi](../rshogi-dl-usi/README.zh-TW.md)。

## 建置與執行

請在儲存庫根目錄執行。所需的 Rust 環境請參閱 [建置步驟](../../docs/build.zh-TW.md)。
以下是在 Bash / Git Bash 中執行的範例。Windows 原生引擎的執行檔請加上 `.exe`。

```bash
cargo build --release -p tools --bin shuffle_psv
cargo run --release -p tools --bin shuffle_psv -- --help
```

通常只需透過 `--bin` 選擇所需的二進位檔。`kifu_player` 與 `dlshogi-onnx`
預設啟用。使用基本 plane / token 模型的 4 個工具，請參閱
[ONNX 模型的輸入](docs/onnx-models.md)。若要移除 TUI 與 ONNX 相依性，請在建置參數中加入
`--no-default-features --features nnue-arch`。
`prepack_nnue` 需額外加上 `--features prepacked-nnue`。
預設的 `nnue-arch` 包含通用實作，以及 1536x15x32、1536x15x64、2304x15x64 與 5 種 FT 的靜態實作，
會以靜態方式載入對應的無擴充 LayerStacks。PSQT、Threat、effect bucket、
指定 `ls_bucket=`、其他維度、prepacked 與 architecture override 則會使用通用實作。
其他維度亦可透過加入 `--features layerstacks-<尺寸>` 以靜態方式載入。`<尺寸>` 中間的數字為
扣除 shortcut 後的值。與實際維度的對應請參閱 [NNUE 對應表](../../docs/nnue-supported-architectures.zh-TW.md#layerstacks)。
gensfen 與 rescore_psv 的 NativeBackend 會在載入日誌中輸出
`NNUE LayerStack implementation=static|dynamic`。
僅包含單一 NNUE 組態的快速建置（`rescore_psv`、`gensfen` 等直接呼叫 rshogi-core 的 NNUE 評估與搜尋的工具），請參閱
[rescore_psv 的單一組態建置](docs/rescore_psv.md#単一構成の-build)。
`rescore_psv` 的 `--dlshogi-onnx-model` 接受基本 plane 格式與 `stm-tokens-v1` 的模型。
支援的 EP 與輸入輸出規範請參閱 [rescore_psv](docs/rescore_psv.md#stm-tokens-v1-モデル)。
若外部 USI 輸出 `info string Error:`，將會停止處理，不會儲存無效的評估值。
`expand_psv_from_policy` 支援基本 plane 格式、`stm-tokens-v1` 與擴充 plane 格式（AobaZero）的策略輸入。
支援的 EP 與輸入輸出規範請參閱 [expand_psv_from_policy](docs/expand_psv_from_policy.md)。
直接載入靜態 LayerStacks 的診斷工具（`bench_nnue_eval` / `eval_sfens` / `nnue_saturation` /
`verify_nnue_accumulator`）需要 tools 的 `layerstack-arch` feature（包含於 `nnue-arch` 中）。
請依照要診斷的模型指定尺寸。由於 feature 名稱中間的數字不包含 shortcut，
實際維度為 1024×16×64 的模型請使用 `layerstacks-1024x15x64`。
尺寸對應請參閱 [NNUE 對應表](../../docs/nnue-supported-architectures.zh-TW.md#layerstacks)。

當網路包含 `ls_bucket=` 時，[`eval_sfens`](docs/eval_sfens.md)、[`nnue_saturation`](docs/nnue_saturation.md) 與
[`bench_nnue_eval`](docs/bench_nnue_eval.md) 會自動選擇該 routing。
LayerStacks 最多支援 64 個 bucket（含 PSQT 時最多 32 個），`ls_bucket=` 最多支援 3 個軸。
[`nnue_saturation`](docs/nnue_saturation.md) 會使用網路的 QA（127 或 255）進行 FT 因子的飽和判定。
`eval_sfens` 的 L1 診斷與 `bench_nnue_eval` 的 dense 部分量測，會依據網路的 QA 與 Threat 設定產生 L1 輸入。
`gensfen` 等原生工具也會自動選用標頭中的 spec。
各工具的選項指定方式請參閱 [LayerStacks routing 對應表](docs/nnue-routing.md)。
進行 LayerStacks-DenseConcat 比對時，請使用符合 FT 寬度與 Threat 寬度的
[`eval_sfens` 專用 edition](docs/eval_sfens.md#layerstacks-denseconcat)。

## 快速開始

請將訓練資料、NNUE 模型與進度係數置於 repo 外部的共用根目錄，
並設定至環境變數 `SHOGI_DATA`。請事先準備下列輸入檔案。
每次執行時將輸出命名為不同名稱，即可保留前一次的結果。

### 訓練資料的產生與洗牌

透過 [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md)，可使用 NNUE 或 ONNX 模型進行 MCTS 自我對局，以產生 HCPE3 訓練資料。合法棋步的先驗機率除了均勻分布外，也可由子局面的 NNUE 評估或寧靜搜尋的值來產生（`--prior`）。根節點候選棋步的統計資訊可輸出為 JSON Lines，並能依據強制搜尋與先驗機率的提升，調整策略訓練資料的走訪次數。根節點的先驗機率也可指定 Dirichlet 雜訊。葉節點與根節點的 df-pn 可分別指定節點上限，兩者皆會採用守方存在分支的將死。LayerStacks 的 NNUE 可使用標頭中的 `ls_bucket` 設定。
指定 `--onnx` 時，可逐局以 DL 模型的策略與價值產生資料。
可透過 [select_disagreement_starts](docs/select_disagreement_starts.md) 排除將死標籤，在 DL 評估範圍內挑選出差異較大的起始局面，並以 `--startpos-file` 指定。產生時也可指定認輸門檻與稽核用的繼續對局。
透過 [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md)，可從 HCPE3 建立含走訪次數的 DL 訓練資料列。使用 `--skip-invalid-games` 可排除包含非法棋步等的對局；使用 `--value-eval-weight` 可混合勝負與局面評估。也可依選項排除與局面重複判定相關的訓練資料列、將死評估尾段的訓練資料列，以及因達到最大手數而終局的對局。

透過 [psv_to_dl_rows](docs/psv_to_dl_rows.md)，可直接將已洗牌的 PSV 讀取為 DL 訓練資料列，並可選擇加入 ONNX 策略及儲存 HCPE3。可依需要設定 GPU 記憶體上限。可指定單一標籤與 dual-label，接續執行時會 seek 至指定的資料列。
透過 [psv_to_hcpe3_policy](docs/psv_to_hcpe3_policy.md)，可為 PSV 加上 ONNX 模型的合法著法策略，產生用於 DL 訓練的 HCPE3。可依 PSV 的 padding 或入玉分類切換模型。
[hcpe3_fit_eval_scale](docs/hcpe3_fit_eval_scale.md) 會估算各來源檔案的評估值尺度。輸出的 `inverse_a` 可用於資料列轉換的 `--value-eval-scale` 或重新標註的 `--eval-scale`。
[relabel_hcpe3](docs/relabel_hcpe3.md) 會將 ONNX 模型的策略與獲勝機率混入 HCPE3 的走訪分布與各棋步評估值中。
使用 [hcpe3_duplicate_stats](docs/hcpe3_duplicate_stats.md) 的 `--conflict-rates` 可計算系列內與手數區間內的衝突率。預設會統計 HCPE3 訓練資料列中相同局面的重複率與訓練標籤的差異。

```bash
# 請將 model.bin 替換為要使用的評估函數。
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"
cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

`gensfen` 結束時會顯示局面數量，並將 PSV 與結果 JSONL 儲存至指定位置。
使用 `search-tree-sample` feature 時，也可將搜尋樹內的局面抽樣至另一個 PSV 檔案。
抽樣的局面可在保留標記的情況下重新評估與展開。
[rescore_psv](docs/rescore_psv.md) 在以 ONNX 對所有 PSV 接續附加寫入時，會比對既有的輸出。基本 plane 格式也支援讀取僅含 value 的 ONNX（不含 `output_policy`）。
[psv_entered](docs/psv_entered.md) 用於擷取入玉的資料列、建立 dual-label PSV、替換入玉的 base score，以及透過 `merge-score` 替換單一標籤的 score。
[expand_psv_from_policy](docs/expand_psv_from_policy.md) 也會將父局面的標記繼承至展開後的局面。
需要 LayerStacks 的 routing 與進度係數的模型，請依照
[啟動時的設定條件](docs/nnue-routing.md#起動時の設定条件)指定。
`shuffle_psv` 指定區塊大小是為了避免將全部資料常駐於記憶體中。關於記憶體、暫存磁碟空間與
中斷時的處理方式，請參閱 [shuffle_psv](docs/shuffle_psv.md)；關於產生過程的 drain 與接續執行，請參閱
[gensfen](docs/gensfen.md)。訓練本身由外部訓練程式執行。
使用 [bullet-shogi](https://github.com/SH11235/bullet-shogi/tree/shogi-support) 的訓練步驟，請參閱該儲存庫的文件。

### 雙引擎對局與統計

請準備已完成評估函數等初始設定的 USI 引擎。
使用相同二進位檔比較模型的範例，請參閱 [tournament](docs/tournament.md)。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"
cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

`--games 10` 代表先後手各 10 局，因此此範例為互換先後手共 20 局。
使用起始局面集進行比較時，請加上 `--startpos-file`。
關於依 NPS 校正 Fischer 計時（`--nps-scaling`）與 Linux 的 NUMA 綁定（`--cpu-affinity numa`），請參閱
[tournament 的計時校正與 CPU 分配](docs/tournament.md#機械の速さによる時計の補正---nps-scaling)。
各引擎在對手回合預先搜尋的設定，可透過 `--ponder 0:true 1:false` 指定。
命中時會確認 PV 開頭與 bestmove 一致後才採用評估值，並個別檢查嚴格的主 PV。
詳情請參閱 [ponder 設定與 CPU 分配](docs/tournament.md#相手手番の思考ponder)。
以 3 個以上引擎對局時，各 worker 常駐的引擎數量預設最多為 2 個。
若要變更，請使用 [`--max-live-engines-per-worker`](docs/tournament.md#エンジンの常駐数とメモリ)。
關於中斷、動態變更局數與 SPRT，請參閱 [tournament](docs/tournament.md)；
關於啟動時的記憶體分頁類型及不完整對局輸入的處理，請參閱 [analyze_selfplay](docs/analyze_selfplay.md)。
`engine_init.jsonl` 也會記錄啟動與初始化的失敗，若無法建立處理程序，PID 會記為 `null`。
`tournament` 會將對局期間或 `new_game` 時出現的 `info string Error:` 視為對局錯誤並重試。
若在啟動或初始化時收到此通知，則會停止賽事。
一般對局 worker 結束時，若偵測到引擎異常終止，或超過等待結束期限後遭強制終止，該次 run 將視為無效。

### 搜尋運作確認

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

以子力評估進行簡短搜尋，於主控台顯示 NPS，並將 JSON 儲存至 `benchmark_results/`。
使用 NNUE 進行效能比較時，請明確指定 `--nnue-file` 與所需的 routing，並統一
[benchmark](docs/benchmark.md) 或 [search_only_ab](docs/search_only_ab.md) 的條件來量測。

## 共通注意事項與相關資料

- 各 CLI 的所有選項可透過 `cargo run --release -p tools --bin <名稱> -- --help` 確認。
- 共用的輸入檔案收集不會默默排除無法讀取的目錄，而是會回傳錯誤。
- 輸入輸出的保護、覆寫與接續執行規則因工具而異，請確認各 doc 中關於輸出的說明。
- [prep_hcpe](docs/prep_hcpe.md) 會依據記憶體預算切換 shuffle 方式，並在開始時顯示使用量估算。
- [HCPE 的 38 byte 格式與 padding](docs/hcpe-format.md)、[LayerStacks routing 與進度係數](docs/nnue-routing.md)。
- CSA client 的日誌為單局統計。結果未定的對局會從勝負統計與訓練資料擷取中排除，不納入 SPRT 對象。
  詳情請參閱 [分析](docs/analyze_selfplay.md) 與 [KIF 轉換](docs/jsonl_to_kif.md)。
- [jsonl_to_kif](docs/jsonl_to_kif.md) 會使用 meta 中的對局者標籤，輸出反映先後手互換的 KIF。
- Floodgate 的 HTTPS 擷取會使用 OS 的憑證存放區。最小化的 Linux 容器請先備妥 `ca-certificates`。
  加密 provider 為 `ring`，建置時需要 C 編譯器（不需要 CMake / NASM）。
- [指令範例集](examples/README.md)、[訓練資料的新增管線](docs/training_data_pipeline.md)。
- CSA 連線用戶端位於另一個 crate。請參閱 [csa_client 的操作步驟](../rshogi-csa-client/examples/README.md)。

`master rejoin` 可透過 `--opp-records --opp-bench --bridge-replies`，採用與檢查相同的對手棋步與傳播方式。`master exit-report` 的斷點只會針對 walk 中該局面輪到 RAMU 一方下棋的組合，來判定權重與目標。達到目標的樹中，離開開局庫後的第一個局面會沿著來源資料的單一路徑追蹤，並區分為有望與未決。`--own-alts` 會連同 walk 停止的局面一併回報自己的替代棋步，並將下棋後緊接著有對手合法棋步、且在未被排除的路徑上存有未決 alt 的根節點加入佇列。

來源資料之間的 main 變更、到達走法順序與應手延續率，請參閱 [book_mine master main-changes](docs/book_mine.md#master-main-changes-元データの-main-の変更)；固定紀錄冊範圍則請參閱 [master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) 的 `--journal-limit`。
