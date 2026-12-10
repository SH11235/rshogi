<!-- i18n-source: f308d18625d11da1bcb017a3c43caecaf02927dd -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi-book

`rshogi-book` 是用來讀取純文字開局庫 `.db`（`YANEURAOU-DB2016`）與二進位開局庫 `.ybb`（`YANE-BINBOOK-V1`），並在 root 局面 probe 1 步開局庫棋步的 crate。在 USI 整合中，`rshogi-usi` 的 Book 相關選項會反映到 `BookOptions`。

## 開局庫 probe 選項

| USI 選項 | 預設值 | 說明 |
| --- | --- | --- |
| `USI_OwnBook` | `true` | 是否使用開局庫的總開關。設為 `false` 時不會進行 probe。 |
| `BookFile` | `no_book` | 開局庫檔名（`.db` 或 `.ybb`）。若為 `no_book` 或空字串則不載入開局庫。若指定 `.db` 但檔案不存在，而同名的 `.ybb` 存在時，則改讀該 `.ybb` 檔案，詳見[下文](#二進位開局庫-ybb)。若同一目錄下有 `<名稱>-000.db` 等優先開局庫，會先從優先開局庫查詢，詳見[下文](#優先開局庫)。 |
| `BookExploreFile` | `<empty>`（空字串、停用） | 針對指定局面以等機率選取開局庫棋步的 UTF-8 檔案。 |
| `BookDir` | `book` | 用來解析相對路徑 `BookFile` 的目錄。 |
| `BookMoves` | `16` | 至此手數為止使用開局庫。 |
| `BookEvalDiff` | `30` | 只保留與候選棋步中最大 value 差距在此數值以內的棋步。 |
| `BookEvalBlackLimit` | `0` | 輪到先手時採用的 value 下限。 |
| `BookEvalWhiteLimit` | `-140` | 輪到後手時採用的 value 下限。 |
| `BookDepthLimit` | `0` | 第一順位棋步的 depth 下限。`0` 表示停用。 |
| `BookEvalBlackDiff` / `BookEvalWhiteDiff` | `-1` | root 局面輪到先手 / 後手時的 `BookEvalDiff`。設為 `-1` 時沿用 `BookEvalDiff`。範圍為 `-1` 至 `99999`，詳見[下文](#區分先手與後手的評估值差與-depth-下限)。 |
| `BookDepthBlackLimit` / `BookDepthWhiteLimit` | `-1` | root 局面輪到先手 / 後手時的 `BookDepthLimit`。設為 `-1` 時沿用 `BookDepthLimit`。`0` 表示停用。範圍為 `-1` 至 `99999`。 |
| `NarrowBook` | `false` | 若有 count 資訊，則排除出現率低於 10% 的棋步。 |
| `BookSelectValue` | `false` | 從通過評估值篩選的候選棋步中，選取 value 最大的棋步。同分時的選取方式依 `BookValueTieBreak` 決定。設為 `true` 時，優先順序高於 `NarrowBook` / `ConsiderBookMoveCount` / 等機率隨機抽取。 |
| `BookValueTieBreak` | `count` | `BookSelectValue=true` 時同分棋步的決選方式。`count`：依 count 遞減 → USI 遞增（沿用既有行為）。`depth`：依 depth 遞減 → count 遞減 → USI 遞增。`random`：從最大值的棋步中以等機率選取。 |
| `ConsiderBookMoveCount` | `false` | 設為 `true` 時依 count 比例隨機抽取；若所有 count 皆為 0，則採等機率。 |
| `IgnoreBookPly` | `true` | 忽略 SFEN 中的手數來查詢局面。預設會將手數不同但局面相同的候選棋步合併查詢。若使用的開局庫會依手數選擇不同棋步，請設為 `false`（此時手數也必須一致才會命中；在開局前會先走固定棋步的比賽，或從中途局面開始的對局中，會因手數偏移而無法命中）。 |
| `FlippedBook` | `true` | miss 時改以棋盤旋轉 180° 並互換先後手的翻轉局面重新查詢。 |
| `BookOnTheFly` | `false` | 設為 `true` 時不整檔載入開局庫，而是在每次 probe 時直接從檔案查詢，適用於大型開局庫。詳見[下文](#不整檔載入直接查詢大型開局庫-bookonthefly)。 |

選取順序依序為：先進行合法性驗證、`BookDepthLimit` 及 `BookEvalDiff` / value 下限篩選，再評估 `BookSelectValue`。`BookValueTieBreak` 僅套用於通過評估值篩選的最大值棋步，且優先於 `NarrowBook` / `ConsiderBookMoveCount`。即使 `.ybb` 不包含採用次數，仍可使用 `depth` / `random`。在不含深度的開局庫中，由於所有棋步的 depth 皆為 0，`depth` 的選取方式會與 `count` 相同。優先開局庫維持既有行為，只會採用最先找到該局面的檔案，不會與較低優先順序檔案中的棋步比較或混合。已登錄於 explore 的局面選取亦與過去相同，會優先採用。當 `BookSelectValue=false` 時，則沿用既有流程，先套用 `NarrowBook`，再依 `ConsiderBookMoveCount` 或等機率隨機抽取。

在合法性驗證中，也會排除下出後會回到最近 16 手以內局面的棋步。不過，若其數值小於或等於輪到下棋一方的千日手數值（`DrawValueBlack` / `DrawValueWhite`），由於重複局面並不吃虧，因此予以保留。因己方連續將軍而回到先前局面的棋步，無論數值為何一律排除；因對手連續將軍而回到先前局面的棋步則予以保留。這是因為開局庫在相同局面下可能會選出相同的棋步，一旦回到先前局面，就會不斷重複相同走法而形成千日手，導致無法維持開局庫原本的數值。被排除的棋步會以 `info string book move <棋步> repeats a previous position ...` 通知；若已無剩餘候選棋步，則改為執行搜尋。若有棋步被排除，評估值差（`BookEvalDiff` 等）的基準會取剩餘棋步的最大值與千日手數值兩者中較大的一方。explore 指定的棋步也會比照排除。

## 區分先手與後手的評估值差與 depth 下限

透過 `BookEvalBlackDiff` / `BookEvalWhiteDiff` / `BookDepthBlackLimit` / `BookDepthWhiteLimit`，可為先手與後手分別設定不同的 `BookEvalDiff` / `BookDepthLimit` 數值。評估值差的基準不論 count 為何，一律以候選棋步中的最大 value 為準。例如輪到後手時有 (value 100, count 10) 與 (value 120, count 5) 這 2 步棋，若 `BookEvalWhiteDiff=0`，則只會保留 value 120 的棋步。共用的 `BookEvalDiff` 同樣以候選棋步中的最大 value 為基準。

- 每次 probe 時都會檢查 root 局面輪到下棋一方所對應的設定值：若為 `0` 以上則使用該值，若為 `-1` 則使用當下的共用設定值（`BookEvalDiff` / `BookDepthLimit`）。評估值差與 depth 下限會分別決定。
- 即使透過 `FlippedBook` 命中先後手翻轉局面，採用的仍是原始 root 局面輪到下棋一方所對應的設定值。
- 無論 `setoption` 的順序為何，結果皆相同。即使後續修改共用設定值，個別設定值仍會保留；若將個別設定值設為 `-1`，則恢復為使用共用設定值。超出範圍或非數值的輸入會被忽略，並於標準錯誤輸出警告（`info string Warning: ...`）。
- 篩選開局庫棋步時，info string 會輸出實際採用數值所對應的選項名稱（共用值為 `BookEvalDiff`，個別值為 `BookEvalBlackDiff` 等）。

範例：若設定 `BookEvalDiff=30`、`BookEvalBlackDiff=10`、`BookEvalWhiteDiff=-1`，則評估值差為先手 10、後手 30。此時若改為 `BookEvalDiff=50`，會變成 10 / 50；若再改為 `BookEvalBlackDiff=-1`，則會變成 50 / 50。

以下為設定範例：使用開局庫至第 200 手，先手與後手的評估值差皆設為 0，depth 下限先手停用、後手設為 5（`BookFile` 請依實際使用的開局庫調整）。透過 `NarrowBook=false` 停用依出現率排除的功能，以 `ConsiderBookMoveCount=false` 不依 count 加權並改採等機率隨機抽取（前提為 `BookSelectValue` 維持預設的 `false`）。以 `IgnoreBookPly=true`（與預設值相同）忽略手數查詢，並以 `BookOnTheFly=true` 不整檔載入、直接於檔案上搜尋。

```text
setoption name BookFile value user_book1.db
setoption name BookMoves value 200
setoption name BookEvalBlackDiff value 0
setoption name BookEvalWhiteDiff value 0
setoption name BookDepthBlackLimit value 0
setoption name BookDepthWhiteLimit value 5
setoption name NarrowBook value false
setoption name ConsiderBookMoveCount value false
setoption name IgnoreBookPly value true
setoption name BookOnTheFly value true
```

## 不整檔載入直接查詢大型開局庫 (BookOnTheFly)

預設（`BookOnTheFly=false`）在 `isready` 時會將整個開局庫檔案載入記憶體。由於記憶體用量與 `isready` 耗時會隨開局庫大小成正比增加，面對超過數百萬局面的開局庫時，請使用 `setoption name BookOnTheFly value true`。只要檔案依規定順序排列，除了無棋步局面（見下文）外，probe 的結果（候選棋步、value、depth、採用次數，以及經過各項篩選、`IgnoreBookPly`、`FlippedBook`、`BookExploreFile` 後的選取結果）皆與整檔載入相同。`.ybb` 的 on-the-fly 模式不會檢查排序，因此若未正確排序，部分局面將無法命中。

- **檔案排序**：`sfen` 行必須依 SFEN 字串（位元組）順序排列，rshogi 開局庫工具的輸出即為此順序。只要手數不同但相同的局面彼此相鄰，排序時包含手數或去除手數皆可。`isready` 時會從檔案中抽樣 1,024 處檢查排序，若發現逆序，則會輸出 `info string Error opening book file ...: book file is not sorted by SFEN ...` 並在不使用開局庫的情況下繼續執行。由於採用抽樣檢查，局部的排序錯亂可能會被漏檢（該局面將無法查到）。
- **常駐資源**：僅保留開啟中的檔案控制代碼，不建立索引。引擎的記憶體用量不會隨開局庫大小而增加。
- **`isready`**：僅開啟檔案並抽樣檢查排序，不論開局庫大小皆可迅速完成。
- **probe**：透過在檔案上進行二元搜尋來查詢局面。單次查詢的讀取量包含：次數與檔案大小對數成正比的小型讀取（每次約 8 KiB），以及去除手數後相同局面的所有行（若有不同手數的重複項目則全數讀取）。若資料已在 OS 的檔案快取中，可在不到 1 毫秒內完成；若未命中快取，耗時則取決於儲存裝置的隨機讀取速度。由於需要補齊 ponder 以及進行 `FlippedBook` 重新查詢，單次 probe 可能會執行數次查詢。
- **讀取錯誤**：probe 期間若發生讀取錯誤或遇到非 UTF-8 的行，會將該局面視為無開局庫並輸出 `info string Error reading book file: ...`。為了補齊 ponder 而查詢子局面時若發生錯誤，則不輸出任何訊息，直接回傳不帶預測對手應手的 bestmove。若採用整檔載入，此類情況在 `isready` 階段就會直接載入失敗。
- **無棋步局面**：若命中沒有棋步行的 `sfen` 行，會視為無開局庫，即使啟用 `FlippedBook` 也不會重新查詢翻轉局面。整檔載入不會登錄此類局面，因此會改查翻轉局面；這是選取結果可能與整檔載入不同的唯一情況。
- 上述關於排序、抽樣與讀取量的說明適用於純文字格式 `.db`，`.ybb` 請參考[下文](#二進位開局庫-ybb)。

### 更換開局庫檔案

在 `BookOnTheFly=true` 時，每次收到 `isready` 都會重新開啟檔案。只要在對局空檔放置新的開局庫並送出 `isready`，下一場對局起就會查詢新的檔案。

- 更換檔案時，請先以其他檔名寫出，再透過 `mv` 取代（rename），或改用不同檔名並變更 `BookFile`。若直接覆寫開啟中的檔案，在下次 `isready` 之前的 probe 可能會讀到尚未寫完的內容。
- 在 Windows 上，取代開啟中的檔案有時會失敗，此時請改用不同檔名並變更 `BookFile`。

整檔載入（`BookOnTheFly=false`）在讀取的檔案路徑（包含優先開局庫在內、解析後的路徑）與 `IgnoreBookPly` 皆與上次相同時，`isready` 不會重新讀取。若更換了相同路徑的檔案，請重新啟動引擎或變更 `BookFile`。

### 驗證與整檔載入結果一致的方法

可使用以下測試，針對實際的開局庫檔案，驗證所有局面（包含不同手數與先後手翻轉）的查詢結果及 probe 選取結果皆與整檔載入一致（不含無棋步局面）。

```bash
RSHOGI_BOOK_EQUIV_PATH=/path/to/book.db cargo test --release -p rshogi-book -- --ignored
```

## 二進位開局庫 (.ybb)

在 `BookFile` 指定 `.ybb`（`YANE-BINBOOK-V1`）時，可以使用與純文字 `.db` 相同的選項。格式是透過檔案開頭的 magic 來辨識。若在 `BookFile` 指定 `.db` 但該檔案不存在，而將副檔名改為 `.ybb` 的檔案存在時，便會改讀該檔案，並輸出 `info string book file fallback: <.db> -> <.ybb>`。

- **查詢方式**：從局面產生 YaneuraOu 格式的 PackedSfen，並對依 PackedSfen 順序排列的 index 進行二元搜尋。當 `IgnoreBookPly=false` 時，僅在手數也一致的情況下才會命中（`.ybb` 對同一盤面只能保留 1 筆資料，因此不會出現手數不同的重複項目）。`FlippedBook` 會改以先後手翻轉後的局面重新查詢，並將查到的棋步翻轉。缺少玉將等無法轉換為 PackedSfen 的局面則無法查詢。
- **未儲存的資訊**：未儲存 ponder 與採用次數（count）；各棋步的 depth 則分為有儲存（flags 的 bit0）與未儲存（視為 0）兩種版本。ponder 會以查詢子局面所得的首位棋步補齊，`ConsiderBookMoveCount` 會以等機率處理，`NarrowBook` 則不執行任何動作。
- **與 `.db` 的 probe 結果一致的條件**：由相同局面集合的 `.db` 轉換而來的 `.ybb`，且滿足以下條件：`.db` 不包含 ponder、同一局面內各棋步的 count 皆相同、`.ybb` 存有 depth（flags 的 bit0）或設定 `BookDepthLimit=0`，且未啟用依賴 count 的選項（`NarrowBook=false` 且 `ConsiderBookMoveCount=false`）。若使用 count，`.db` 會依 count 篩選棋步並進行加權隨機抽取，而 `.ybb` 不會篩選且採等機率抽取，因此選出的棋步可能會不同。
- **無棋步局面**：若命中的局面有 0 個棋步，會視為無開局庫資料，即使啟用 `FlippedBook` 也不會改以翻轉局面重新查詢。若是因手數不同而未命中，則會重新查詢。
- **整檔載入（`BookOnTheFly=false`）**：直接將整個檔案原樣載入。記憶體用量與檔案大小相同，變更 `BookFile` 等設定並重新載入時，在新舊資料同時存在期間會暫時達到 2 倍。對於大型 `.ybb` 檔案，建議使用 `BookOnTheFly=true`。`isready` 耗費的時間即為讀取檔案的時間。
- **`BookOnTheFly=true`**：僅讀取 header（32 byte），index 與棋步皆直接從檔案查詢。不會抽樣檢查排序。index 必須依 PackedSfen 的位元組順序排列，若未依序排列，會導致部分局面無法命中。每次查詢僅讀取 index 的 44 byte（讀取次數為局面數的對數）以及該局面的棋步。
- **損毀的檔案**：包含未知 flags、長度相對於局面數不足的檔案，以及副檔名為 `.ybb` 但 magic 不符的檔案，在開啟時便會予以拒絕（會先確認 header 再讀取主體資料）。副檔名非 `.ybb` 且 magic 也不符的檔案，則會視為純文字 `.db` 讀取。棋步區塊在中途截斷的局面，會視為 probe 的讀取錯誤處理。

可使用實際的 `.ybb` 與相同局面集合的 `.db`（依扣除手數後的 SFEN 順序排列），從 `.db` 中等間隔抽取局面，驗證兩者的查詢結果與 probe 選取結果是否一致（若省略 `.db`，則只會查詢無讓子的初始局面）。

```bash
RSHOGI_YBB_PATH=/path/to/book.ybb RSHOGI_YBB_DB_PATH=/path/to/book.db \
  cargo test --release -p rshogi-book -- --ignored real_ybb
```

## 優先開局庫

在查詢 `BookFile` 之前，會先查詢其他帶編號的開局庫檔案。
若 `BookFile=user_book1.db`，會依下列順序查詢同一目錄下的檔案。

```text
user_book1-000.db
user_book1-001.ybb
user_book1-002.db
...
user_book1.db
```

- **編號**：從 `000` 開始逐一遞增 1 尋找，遇到第一個缺號即停止搜尋（若沒有 `000`，則不使用優先開局庫）。不足 3 位數的編號會補 0，`1000` 起則維持原位數。
- **副檔名**：每個編號使用 `.db` 或 `.ybb` 皆可。若兩者同時存在，會採用與 `BookFile` 相同副檔名的檔案，並輸出 `info string priority book file exists twice. use : <路徑>`。若 `BookFile` 不是以 `.db` / `.ybb` 結尾，則不會尋找優先開局庫。
- **查詢方式**：從第一個檔案開始依序查詢局面，只有在未收錄該局面（包含 0 個棋步的局面）時，才會繼續查詢下一個檔案。若 `FlippedBook=true`，會在每個檔案中連同翻轉局面一併查詢後，才進到下一個檔案。若在命中的檔案中，經 `BookEvalDiff` 等條件篩選後沒有剩餘候選棋步，也不會繼續查詢後面的檔案。為補齊 ponder 而查詢子局面時，亦採用相同順序。沒有棋步行的 `sfen` 行，在 `BookOnTheFly=true` 的純文字 `.db` 與 `.ybb` 中會視為「0 個棋步的局面」而繼續查詢下一個檔案；在整檔載入的純文字 `.db` 中則不會將其登錄為局面，因此會改查翻轉局面。
- **讀取錯誤**：若在 probe 期間發生檔案讀取錯誤，該局面會視為無開局庫資料，且不會繼續查詢後面的檔案。這是因為無法確認讀取失敗的檔案是否收錄了該局面，若改選較低優先順序檔案中的棋步，可能會違背由前面檔案覆寫棋步的原意。至於載入時（`isready`）的失敗可從錯誤訊息行得知，因此會略過該檔案並繼續使用其餘檔案。
- **選項**：`BookOnTheFly`、`IgnoreBookPly`、`FlippedBook`、`BookEvalDiff` 等選項皆適用於所有檔案。
- **`isready`**：會依查詢順序對每個檔案輸出 `info string book loaded: ...`（整檔載入）或 `info string book opened on the fly: ...`。無法讀取的檔案會輸出錯誤訊息並略過，接著以其餘檔案繼續執行。新增或刪除優先開局庫檔案後，會在下一次 `isready` 時重新載入。

## 指定局面的開局庫棋步隨機選取

透過 `setoption name BookExploreFile value book/explore.txt` 指定檔案，並在 `isready` 時載入。
傳入空字串或 `setoption name BookExploreFile value <empty>` 可停用此功能。
相對路徑以執行時的工作目錄為基準（不使用 `BookDir`）。路徑變更後，會在下一次 `isready` 時重新載入。若要在載入成功後重新載入相同路徑，請先將設定值設為空字串，再重新指定相同路徑。

```text
# 在無讓子的初始局面測試兩個開局庫棋步（手數欄位可省略）
sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1 7g7f 2g2f
```

空行以及去除行首空白後以 `#` 開頭的行會被忽略。每一行的格式為 `sfen <盤面> <輪到哪一方> <持駒> [<手數>] <USI棋步> [<USI棋步> ...]`。
局面鍵值會正規化持駒順序等項目，並忽略手數。相同局面的行以後出現者為準，同一行中的重複棋步會合併為一個。
格式錯誤的行會輸出附帶行號的 `info string` 警告並予以忽略，載入完成後會通知已登錄的局面數。
若無法讀取檔案（包含無效的 UTF-8 編碼），會輸出警告並維持未載入狀態；即使路徑相同，下一次 `isready` 時仍會重試載入。

僅適用於滿足 `USI_OwnBook`、`BookMoves` 且命中開局庫的局面。
若無法直接命中且 `FlippedBook=true`，也會搜尋翻轉局面，並將指定的棋步翻轉後使用。
在指定棋步中，會將合法且存在於開局庫內的棋步依所列順序納為候選棋步，並使用既有的 `BookRng` 以等機率隨機選取。
此選取方式優先於評估值差、評估值下限、深度、`NarrowBook`、`BookSelectValue` 與 `ConsiderBookMoveCount`，而 ponder 仍會照常依據所選的開局庫棋步來解析。
非法棋步或不存在於開局庫中的棋步會被排除，且載入後針對每組「局面與棋步」僅警告一次。
若無剩餘候選棋步，會退回一般選取流程；未列於清單中的局面或設定為空時，則維持原本的行為。
選取時會以 `info string book explore: 2g2f from [7g7f, 2g2f]` 的格式記錄。
