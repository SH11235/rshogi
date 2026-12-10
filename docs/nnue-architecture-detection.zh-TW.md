<!-- i18n-source: 472d2d3a048155ec34c2dbb580ff238009f08897 -->
[日本語](nnue-architecture-detection.md) | [English](nnue-architecture-detection.en.md) | [简体中文](nnue-architecture-detection.zh-CN.md) | **繁體中文**

# NNUE 架構自動偵測

模型的接受條件請參閱 [NNUE 支援表](nnue-supported-architectures.zh-TW.md)，
edition 的選擇請參閱 [建置指南](build.zh-TW.md)。
載入時會綜合檔案版本、標頭與 payload 大小來進行判定。

## 各 edition 的偵測規則

| 模型 | universal edition | 固定・family edition |
|---|---|---|
| HalfKX（HalfKP / HalfKA 系列） | 若符合已知的 payload 大小，則優先採用該維度；若未符合，則驗證並使用標頭中的維度 | 選擇符合已知 payload 大小的組態，拒絕未包含於建置中的組態 |
| LayerStacks | 從標頭讀取 FT、維度、擴充與儲存的 bucket 數量，並於執行時期建立組態 | 將標頭的組態與建置中包含的 FT、維度、擴充進行比對 |

HalfKX 的特徵集與活化函數同樣會從標頭判定。
在 universal 的 Auto 中會檢查 FT 輸入維度；固定 HalfKP 的 reader 則不會檢查此項記載。
不接受訓練用且未合併的 `Factorizer` 權重。
透過優先比對已知的檔案大小，也能支援層維度標示不準確的舊版 nnue-pytorch 模型。
不過，這並不會自動修正所有標頭中的錯誤。

由於 LayerStacks 的 FT 採用 LEB128 壓縮，因此不會從檔案大小反推層的維度。
`0x7af32f20` 為儲存 9 個 bucket 的格式，`0x7af32f21` 則是在標頭中記錄儲存數量的格式。
由於 bucket 的分派方式無法僅從模型形狀決定，因此還需要與訓練時相同的 routing 設定。

### HalfKX 與已知大小的比對

扣除標頭長度後的大小，會與各特徵集已知的 `L1 / L2 / L3` 進行比對。
payload 為下列各項的總和：

```text
network_payload = FT_bias + FT_weight
                + l1_bias + l1_weight + l2_bias + l2_weight
                + output_bias + output_weight
```

各項大小皆以位元組為單位。標頭為 `12 + arch_len` 位元組，FT 與網路的 hash 共 8 位元組。
在已知大小的比對中，不含 hash 的 payload、加上 hash 後的 payload + 8，
以及再額外加上 bullet 格式 1～63 位元組填充（padding）的大小，都會視為相符。
universal 會檢查結尾是否為重複的 `bullet` 標記；固定 HalfKP 的 reader 則不檢查結尾。

對於未知大小，universal 會依標頭維度計算所需的位元組數，並拒絕 payload 不足或結尾無效的檔案。
在固定・family edition 中，若不符合已知大小，會回傳 `Unknown architecture` 以及與候選項目之間的差值。
支援的維度一覽整理於 [NNUE 支援表](nnue-supported-architectures.zh-TW.md#halfkp--halfka-系列)。

## 特徵集的明確校正

若透過 USI 的 `NNUE_ARCHITECTURE` 明確指定特徵集，universal 與固定 edition 兩者皆會使用
指定的特徵集。此設定可校正誤寫的 feature 名稱或 FT 輸入維度，但
payload 的形狀與長度仍須符合所選的特徵集。
此選項並非用來任意替換活化函數、層的維度或其他 metadata。

一般情況下請使用 `Auto`。無法透過 override 強行載入不同結構配置或中途截斷的檔案。
LayerStacks 專用的 `0x7af32f21` 無法作為 HalfKX 載入。

## 評估值的 scale

HalfKP 的 `fv_scale` metadata 僅採用 1～128 的整數。
若為 0、負數、超過 128、格式無效或沒有 metadata，則使用預設值 24，單純此情況不會視為載入錯誤。

USI 的 `FV_SCALE=0` 會使用模型的 metadata 或預設值。
明確指定的正數值會優先於 metadata。模型 metadata 的允許範圍與 USI override 的規範各自獨立。
`FV_SCALE` 僅用於換算評估值，不會轉換權重的量化格式。

## 無法載入時的處理方式

1. 確認所用的 edition 是否符合模型的特徵集、維度、活化函數與擴充。
2. 若標頭有誤寫，請先確認發布來源標示的特徵集，再指定 `NNUE_ARCHITECTURE`。
3. 若出現 `Unknown architecture` 或 payload 不足，請確認格式是否不同，或檔案在傳輸過程中是否缺損。
4. 若發生 LayerStacks 的 routing 錯誤，請依照 [支援表的設定步驟](nnue-supported-architectures.zh-TW.md#分派方式設定) 處理。

## 實作參考

- `crates/rshogi-core/src/nnue/network.rs`: 載入進入點與依 edition 分派
- `crates/rshogi-core/src/nnue/spec.rs`: 標頭解析、透過 `network_payload_halfkp` /
  `network_payload_halfka_hm` / `network_payload_halfka` 進行大小計算，
  以及透過 `detect_architecture_from_size` 比對已知大小
- `crates/rshogi-core/src/nnue/dynamic_halfkx.rs`: universal 的 HalfKX reader
- `crates/rshogi-core/src/nnue/dynamic_layer_stacks.rs`: universal 的 LayerStacks reader

## 參考

- [AobaNNUE](https://github.com/yssaya/AobaNNUE): HalfKP 768×2-16-64 的發布來源
- [bullet-shogi](https://github.com/SH11235/bullet-shogi): NNUE 訓練器
