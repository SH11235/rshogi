<!-- i18n-source: 9eda885bd5061e7856031ae03f0f82e2ee5303d5 -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# rshogi-core

這是一個以 Rust 開發的將棋引擎函式庫，提供局面表示、位元棋盤合法棋步產生、NNUE 評估、具備 Null Move、Futility、LMR 等剪枝機制的 Alpha-Beta 搜尋、無鎖置換表、時間管理，以及採用 Lazy SMP 的平行搜尋。NNUE 支援 HalfKP / HalfKA 系列與 LayerStacks，預設的 `edition-universal` 會依據模型選擇組態。

## 新增相依套件

```toml
[dependencies]
rshogi-core = "0.11"
```

需要 Rust 1.95 以上版本。若從 0.10 系列更新，請參閱 [CHANGELOG](https://github.com/SH11235/rshogi/blob/main/CHANGELOG.md) 中的「rshogi-core 0.11.0 / 函式庫使用者遷移」。

## 最小搜尋範例

開始搜尋前，請先載入 NNUE 或明確啟用 Material 評估。以下範例不使用額外的模型檔案，而是以 Material 評估對無讓子的初始局面搜尋至深度 4。若在兩者皆未設定的情況下進行評估，程式將會 panic。

```rust
use rshogi_core::eval::material::{self, MaterialLevel};
use rshogi_core::position::{Position, SFEN_HIRATE};
use rshogi_core::search::{LimitsType, Search, SearchInfo};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    material::set_material_level(MaterialLevel::Lv2);
    let mut pos = Position::new();
    pos.set_sfen(SFEN_HIRATE)?;

    let mut search = Search::new_with_eval_hash(16, 1);
    let mut limits = LimitsType::new();
    limits.depth = 4;
    let result = search.go(&mut pos, limits, None::<fn(&SearchInfo)>);
    println!("bestmove {}", result.best_move.to_usi());
    Ok(())
}
```

`Search::new_with_eval_hash` 的參數為置換表與評估快取的大小（MB）。`limits.nodes` 可指定所有搜尋執行緒的總節點數，`limits.movetime` 可指定固定的思考時間（毫秒）。可透過 `search.set_num_threads(4)` 變更搜尋執行緒數量。

在 `limits.search_moves` 指定搜尋目標時，合法的不升變也會納入候選。請使用 `Position::to_move` 將棋步正規化為對應該局面的格式。若指定為空，則使用一般搜尋用的棋步產生方式。

## 使用 NNUE

請將模型放在儲存庫外的共用資料目錄 `$SHOGI_DATA/nnue/`。使用 NNUE 時，請改用以下初始化步驟取代上述範例中的 Material 設定，並於開始搜尋前執行：

```no_run
use rshogi_core::{eval::material, nnue};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::env::var_os("SHOGI_DATA").ok_or("SHOGI_DATA が未設定です")?;
    nnue::init_nnue(PathBuf::from(data).join("nnue/model.nnue"))?;
    material::disable_material();
    Ok(())
}
```

`init_nnue` 會設定行程內共用的模型。若先前已啟用 Material 評估，請呼叫 `disable_material()` 將其停用。模型與評估設定請於開始搜尋前完成。使用 LayerStacks 時，請設定符合模型的 bucket 分配方式，並視需要設定進行度係數。關於支援的格式、維度與 routing，請參閱 [NNUE 支援對照表](https://github.com/SH11235/rshogi/blob/main/docs/nnue-supported-architectures.md)；固定 edition 的選擇方式請參閱 [建置指南](https://github.com/SH11235/rshogi/blob/main/docs/build.md)。

### 讀取錯誤

`NNUENetwork::read` 需要 `Read + Seek`，而 LayerStacks FT 的 `read_leb128` 僅需 `Read` 即可使用。LEB128 區塊會依實際讀取到的位元組數配置緩衝區，並在配置權重前驗證元素數量。在預設的 universal edition 中，未壓縮的動態權重陣列在配置前也會比對所需位元組數與輸入的剩餘長度。若這些輸入遭到截斷或元素數量不符，將會回傳 `io::Error`。若這些權重與壓縮緩衝區的配置失敗，在可取得時會以 `ErrorKind::OutOfMemory` 回傳。壓縮區塊的上限為 2 GiB。

## 唯讀局面

`position::StaticPosition` 可從 SFEN，或由棋盤、持駒與輪到哪一方下棋來建立已完成棋子庫存檢查的唯讀局面。可讀取 key、正規 SFEN、棋盤上的棋子、持駒、輪到哪一方下棋、玉將位置，以及是否處於將軍狀態。由於不會初始化所有格子的控制範圍統計、NNUE 棋子表與子力差，因此可為開局庫中的大量局面建立索引，也可用於記譜格式檢查。

```rust
use rshogi_core::position::{StaticPosition, SFEN_HIRATE};

fn main() -> Result<(), rshogi_core::position::SfenError> {
    let diagram = StaticPosition::from_sfen(SFEN_HIRATE)?;
    let key = diagram.key();
    let position = diagram.into_position()?;
    assert_eq!(position.key(), key);
    Ok(())
}
```

`StaticPosition` 不會公開執行棋步與評估的 API，也不會公開 `Position` 的參照。`into_position()` 會完整初始化控制範圍、NNUE 棋子表與子力差等資料後，再回傳一般的 `Position`。`Position::set_sfen` / `set_from_parts` 同樣會建構完整的局面。

## LayerStacks 的 progress 係數

`nnue::get_layer_stack_progress_kpabs_weights()` 會回傳具備所有權的 `ProgressKpAbsWeights`。`&weights` 可作為 `&[f32]` 傳入。即使重新設定或 reset 係數，已取得的快照仍然有效，並會保留至最後一個擁有者釋放為止。

搜尋堆疊會在建立與 reset 時套用係數，搜尋期間則會參照堆疊所持有的係數。固定 edition 與執行時期維度版本的 `NNUEEvaluator` 也會保留相同的 f32 係數，直到 reset 為止。`refresh()` 僅會重新計算累加器，不會更新係數快照。

不接受堆疊參數的底層 API `NetworkLayerStacks::evaluate()` 與 `evaluate_with_diagnostics()`，每次評估時都會取得全域設定的快照。若要將係數的生命週期固定於評估器，請使用 `NNUEEvaluator`。

## 授權條款與參考資料

GPL-3.0-or-later License。
本 crate 參考了將棋引擎 [YaneuraOu](https://github.com/yaneurao/YaneuraOu) 與西洋棋引擎 [Stockfish](https://github.com/official-stockfish/Stockfish)。
