<!-- i18n-source: d9c8b64a89ec8e25ebc588133a3957aad0a3296d -->
[日本語](nnue-supported-architectures.md) | [English](nnue-supported-architectures.en.md) | [简体中文](nnue-supported-architectures.zh-CN.md) | **繁體中文**

# 支援的 NNUE 架構

請使用符合模型格式與形狀的引擎。若要使用多種格式，請選擇預設的
`edition-universal`；若使用固定 edition，則請選擇與模型相符的組態。
建置方式與 edition 清單請參閱[建置指南](build.zh-TW.md)。

模型以 `EvalFile` 指定，`FV_SCALE` 則依發布來源的建議值設定。
使用 LayerStacks 時，也請在 `isready` 之前設定下述的分派方式。

## edition 的選擇與載入條件

此處的「支援」是指已實作對應的 reader 與評估路徑，
並不保證所有已訓練模型與 ISA 組合的推論結果完全一致。
請一併確認發布模型的特徵、量化格式、形狀、擴充功能與 routing。

形狀的 `L1×L2×L3` 為 rshogi 的表示法，分別代表 FT 輸出寬度、第一層全連接層輸出寬度，
以及下一層全連接層輸出寬度。這對應至 tatara 的 `ft_out / l1_out / l2_out`，
最終輸出寬度為 1。例如 tatara 的 `l2_out=64` 即對應本表的 `L3=64`。

| 項目 | `edition-universal` | 固定 edition / family edition |
|----|---------------------|-------------------------------|
| HalfKX 的 FT | HalfKP、HalfKaSplit、HalfKaMerged、HalfKaHmSplit、HalfKaHmMerged | 僅限建置時包含的 FT |
| LayerStacks 的 FT | 上述 5 種、HalfKaHmMerged 的 EffectBucket | 需在建置時包含 FT 與 EffectBucket 設定 |
| HalfKX 的形狀 | 各寬度 1～16384。PairwiseCReLU 的 L1 須為偶數。標頭與 payload 須一致 | 下述靜態組態與建置的組合 |
| LayerStacks 的形狀 | L1 須為正偶數、L2 為 2 以上、L3 為 1 以上，各寬度皆為 16384 以下 | 建置時從下述 11 種組態中選擇 |
| LayerStacks-DenseConcat | 不支援 | 專用 edition。HalfKaHmMerged 的 FT 寬度為 768 / 1024 / 1536 / 2304 / 4096 / 6144 / 8192 / 12288，HalfKaMerged 的 FT 寬度為 1024 / 1536（preset 僅限 Threat 512）。兩者的後段皆為 16-64 |
| HalfKX 的活化函數 | CReLU / SCReLU / PairwiseCReLU | 僅限建置時包含的活化函數 |
| LayerStacks 的活化 | 具備 Product Pooling、混合 SCReLU 與 CReLU 以及 skip 的專用結構 | 相同的專用結構。不支援任意活化圖 |
| PSQT | 從 LayerStacks 的標頭載入 | 包含 `nnue-psqt` 的組態 |
| ThreatProfile | 僅限 profile 0 | 包含與模型相同 profile 的組態 |
| ThreatWidth | 與 FT 相同的全寬 | 全寬，或下述的部分寬度 |
| EffectBucket | 依標頭選擇 2×2 / 3×3、kingfixed / kingbucketed | 需要 `nnue-effect-bucket` 與對應設定 |
| factorized | 不支援訓練用的未整合權重。須匯出為 coalesced 推論格式 | 同左 |

尺寸上限並非記憶體使用量的保證。權重大小會隨著 FT 的輸入維度與輸出寬度、Threat、
EffectBucket 等項目而增加；若是乘積 overflow 或 payload 不足等
載入時可偵測的不一致情形，系統會回報錯誤。記憶體不足時，依執行路徑不同可能導致處理程序終止，請備妥充足的記憶體。即使固定 edition 已具備所需的 FT、大小與擴充功能，
也不會轉換不同的權重排列或量化格式。
並非所有 FT、大小與擴充功能的組合都有具名 preset。
請在[建置指南](build.zh-TW.md)中確認 preset，其餘組合請自行搭配對應的 atomic feature。
family edition 有時也需要額外加入擴充功能。

### 格式與量化

- HalfKX 使用對應的 classic NNUE 標頭與整數 payload。
  FT 的權重與 bias 為 i16，全連接層的權重為 i8、bias 為 i32。
- LayerStacks 為 `0x7af32f20`（儲存 9 個 bucket）或 `0x7af32f21`
  （明確指定儲存數量，1～16 個 bucket）。一般 FT 為經 LEB128 壓縮的 i16，
  全連接層為 i8 權重與 i32 bias，PSQT 為 i32，Threat 權重為 i8。
- LayerStacks（包含 DenseConcat）會依據標頭的 `qa=127` 或 `qa=255` 轉換 FT。
  若無 `qa=` 則使用 127。系統會把棋子與 Threat 的 accumulator 相加後的因子限制在 0 到 QA 之間，
  並將成對乘積分別右移 7 或 9 位元。後段的量化為 QB=64。
  請先將 float checkpoint 匯出為推論用的量化格式。
  `FV_SCALE` 僅用於最終評估值的換算，不會轉換權重的量化格式。

### ThreatProfile 與無法使用的模型

使用 universal 載入非零的 ThreatProfile 時，會回報
`Threat dimensions mismatch: model=…, runtime=…` 載入錯誤；而維度數相同的 profile 4 和 5 則會回報
`runtime threat profiles other than profile 0 are not yet supported` 載入錯誤。
請勿刪除 profile 來強行載入，而應改用對應的固定組態。

| profile | 固定組態須加入的 feature |
|---------|---------------------------|
| 0（全配對） | `nnue-threat` |
| 1 | `nnue-threat,threat-profile-same-class` |
| 2 | `nnue-threat,threat-profile-same-class-major-pawn` |
| 3 | `nnue-threat,threat-profile-step-attacker` |
| 4 | `nnue-threat,threat-profile-full-symdedup` |
| 5 | `nnue-threat,threat-profile-center-symdedup` |
| 6 | `nnue-threat,threat-profile-compact-symdedup` |
| 7 | `nnue-threat,threat-profile-compact-direct` |
| 10 | `nnue-threat,threat-profile-cross-side` |

固定組態也必須確保 FT 與尺寸一致。profile feature 請僅選擇與模型相符的 1 個。
即使 profile 0、4 和 5 的維度數相同，各自的特徵意義仍不同，因此互不相容。
未整合的 `Factorizer`、未知的 FT、大小不符、超出範圍的 bucket 數均視為載入錯誤，
請重新匯出為推論用格式，或重新選擇合適的 edition。

### ISA 與驗證範圍

模型檔案的格式在各 ISA 間通用，但二進位檔請配合執行環境選擇。

| 執行環境 | load / evaluate 的條件 |
|----------|------------------------|
| x86-64 scalar / SSSE3 / AVX2 等 | CPU 必須具備建置時所需的指令集。模型的接受條件與上表相同 |
| AArch64 | 必須針對對應的 target 進行建置。模型的接受條件與上表相同 |
| WASM scalar / SIMD128 | 必須針對支援 scalar 或 SIMD128 的環境進行建置。universal 與 fixed 的模型條件皆與上表相同 |

是否具備 SIMD，並不會讓原本不支援的 ThreatProfile 或模型格式變為可支援。
各 target 的建置方式請參閱[建置指南](build.zh-TW.md)。
此支援表並非針對所有 ISA 進行實際模型一致性測試的清單。

與 tatara 進行比對時，也請留意參考評估器 `eval_sfen` 所支援的 FT 與擴充功能。
以 HalfKaHmMerged 為基準的評估器，無法證明其他 FT 的一致性。
在不加計 PSQT 的參考路徑中，應將含 PSQT 的模型排除於比較對象之外。
使用進度方式時，請將儲存的 bucket 數、實際 routing 數、係數與 `FV_SCALE` 設為一致，
並統一評估值的單位。rshogi [`eval_sfens`](../crates/tools/docs/eval_sfens.md) 的 `score_cp` 是換算為步兵=100 的數值，
因此與 tatara 的輸出比較時請使用 `score`。

## HalfKP / HalfKA 系列

以下為固定組態的 L1 與 L2×L3 組合。universal 的寬度限制請參閱上表。
請確認模型發布來源所標示的特徵、形狀與活化函數。

| L1 | HalfKP | HalfKA_hm | HalfKA |
|----|--------|-----------|--------|
| 256 | 32×32 | 32×32 | 32×32 |
| 512 | 8×64、8×96、32×32 | 8×64、8×96、32×32 | 8×64、8×96、32×32 |
| 768 | 16×64 | 16×64 | 16×64 |
| 1024 | 8×32、8×64 | 8×32、8×64、8×96 | 8×32、8×64、8×96 |

HalfKP 是水匠、tanuki、AobaNNUE 等採用的 classic NNUE 格式。
HalfKA_hm 為 Half-Mirror 格式，HalfKA 則為 Non-mirror 格式。
對於 bullet-shogi 或 nnue-pytorch 的模型，也請勿只看產生軟體的名稱，務必一併確認格式與形狀。

活化函數支援 CReLU、SCReLU、PairwiseCReLU。
系統會於載入時自動偵測，請配合所使用的模型設定。
偵測的詳細說明請參閱[架構自動偵測](nnue-architecture-detection.zh-TW.md)。

## LayerStacks

`edition-universal` 會從模型讀取形狀。
在固定組態中，建置名稱的中間數字是將 `fc_0` 的輸出大小（L2）減去 1 個 shortcut 後的數值。
對應的 edition 請在[建置指南](build.zh-TW.md)中確認。

| L1 | 全連接層輸出大小（L2×L3） | 建置名稱中的大小 |
|----|--------------------------------|------------------|
| 512 | 16×32 | `512x15x32` |
| 768 | 8×32、16×32 | `768x7x32`、`768x15x32` |
| 1024 | 16×32、16×64 | `1024x15x32`、`1024x15x64` |
| 1536 | 16×32、32×32、16×64 | `1536x15x32`、`1536x31x32`、`1536x15x64` |
| 2304 | 16×64 | `2304x15x64` |
| 3072 | 16×32、16×64 | `3072x15x32`、`3072x15x64` |

部分寬度的 Threat 由固定 edition 處理。`ThreatWidth=256` 請選擇 `1536x15x64` 的 `threat256`。
`ThreatWidth=512` 請選擇 `1024x15x64` / `1536x15x32` /
`1536x15x64` / `2304x15x64` 的 `threat512`；`ThreatWidth=768` 請選擇 `1024x15x64` / `1536x15x64` / `2304x15x64` 的
`threat768`。在 DenseConcat 中，`ThreatWidth=3072` 請選擇 6144-16-64 的 `threat3072`，
`ThreatWidth=2816` 請選擇 8192-16-64 的 `threat2816`。若標頭省略 `ThreatWidth`，則表示與 FT 相同的全寬。

LayerStacks 2304-15-64（SplitSkip）會將 `fc_0` 的 1 個輸出專門保留給 skip，並對其餘 15 個輸出進行活化。
此結構的標頭不含 `Head=`。

### LayerStacks-DenseConcat

針對帶有 `Head=DenseConcat,` 的模型，提供 768-16-64 / 1024-16-64 / 1536-16-64 / 2304-16-64 / 4096-16-64 / 6144-16-64 /
8192-16-64 / 12288-16-64 的固定組態。這組數字分別代表 FT 寬度、`fc_0` 輸出數與
`fc_1` 輸出數。系統會對 `fc_0` 與 `fc_1` 的所有輸出套用 SCReLU 與 CReLU，
並將兩層活化結果串接後的 160 個元素傳遞給 `fc_2`。`fc_0` 最後 2 個元素的差值則作為 skip。

請選擇符合模型 FT 類型、FT 寬度、Threat 寬度與 ThreatProfile ID 的 [DenseConcat 專用 edition](build.zh-TW.md#layerstacks-denseconcat)。
4096 以上的 FT 寬度為 DenseConcat 專用。含 Threat 模型的 `Features=` 輸入維度，為棋子特徵的 73,305 (HalfKaHmMerged) / 131,949 (HalfKaMerged) 加上
`Threat=` 的維度數。
目前尚未支援針對 DenseConcat 權重的 SPSA、prepacked 格式、EffectBucket，以及轉換為 YaneuraOu 格式。

### 分派方式設定

標頭含有 `ls_bucket=` 的模型會依該設定選擇 bucket。
此時請將 `LS_BUCKET_MODE`、`LS_PROGRESS_BUCKETS`、`LS_PROGRESS_COEFF` 保持未指定。
標頭不含 `ls_bucket=` 的模型，請指定與訓練時相同的 `LS_BUCKET_MODE`。

| 模型方式 | `LS_BUCKET_MODE` | 額外設定 |
|--------------|-----------------|----------|
| KingRank9 / SFNN k3k3 | `kingrank9` | 無。使用 9 個 bucket 的模型 |
| tatara 模型的浮點數進度方式 | `progresskpabs` | `LS_PROGRESS_BUCKETS` 與 `LS_PROGRESS_COEFF` |
| 載入係數檔案（`f64` LE）並量化至 Q16 以計算進度的方式 | `progresskpabsq16` | `LS_PROGRESS_BUCKETS` 與 `LS_PROGRESS_COEFF` |

- `LS_PROGRESS_BUCKETS` 用於指定訓練時的 bucket 數。範圍為 1～16，且須小於或等於模型的儲存數量。
- `LS_PROGRESS_COEFF` 請指定該模型訓練時使用的進度係數檔案。bucket 數為 1 時不需指定。
- 使用 `kingrank9` 時，請將 `LS_PROGRESS_BUCKETS` 設為 0（未指定），並將 `LS_PROGRESS_COEFF` 保持未指定。
- `progresskpabs` 與 `progresskpabsq16` 的計算結果不同，即使使用相同的係數檔案，也請勿互相替換使用。
- 請依訓練所使用的工具與模型方式選擇 `LS_BUCKET_MODE`。`progresskpabsq16` 會將 Q16 係數的總和與各 bucket 數對應的 logit 門檻值進行比較。與先量化為 256 階再進行分派的 BulletOu 格式相比，僅在 bucket 數為 1、2、4、8、16 時分派結果才會一致，其餘數量（例如 3）則會與訓練端不符。
- 尚未支援結合 k3k3 與進度的方式。

對 SFNN 分派方式的支援與檔案格式的相容性是兩回事。
YaneuraOu SFNN 格式的檔案必須先轉換為 rshogi 可載入的格式。
轉換時請使用 tatara 的 [`net_from_yo`](https://github.com/SH11235/tatara/blob/main/docs/net-from-yaneuraou.md)。
tools 的 native 評估路徑同樣支援這 3 種方式。
適用對象與使用方式請參閱 [tools 的 LayerStacks routing 支援](../crates/tools/docs/nnue-routing.md)。
