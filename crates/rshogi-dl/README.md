**日本語** | [English](README.en.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-dl

将棋の policy/value 推論を共有するライブラリです。基本形式の入力は `input1 [B,62,9,9]`（各色の駒の配置・利き・利き数）と `input2 [B,57,9,9]`（各色の持駒と王手の有無）です。どちらも手番側の特徴を先に並べます。出力は移動方向・成り・駒打ちと移動先を組み合わせた 2187 個の policy logits と、手番側の勝率です。この形式の dlshogi 配布 ONNX モデルを読み込めます。入玉特徴量を含む別形式のモデルは受け付けません。

`Evaluator` は盤面単独の推論だけを行います。合法手への softmax、手順履歴による終局判定、探索統計は呼び出し側の責務です。NNUE の評価ファイルには対応しません。

`cache::CachedEvaluator` は宣言された入力形式の全要素と生の出力を保持する容量固定の wrapper です。基本形式は全 plane の bit 列、token 形式は全 96 byte を key にし、hash が衝突しても完全入力を照合します。0 MiB なら入力作成を省いて委譲します。モデル・provider を所有する evaluator と一緒に構築し、差し替え時は wrapper ごと作り直します。履歴依存の終局値や探索統計は保存しません。宣言した入力だけに依存し、同じ入力に同じ出力を返す backend に使用してください。

`CachedEvaluator::with_storage` / `with_batch_capacity_and_storage` に `PolicyStorage::LegalMoves` を渡すと、1 件に合法手の label と logit と value だけを保存します。完全入力の照合は同じで、合法手の並びも一致したときだけ hit にします。可変長の項目を書き込み順の環状領域に置き、古い項目から上書きします。この保存方式は `Evaluator::evaluate_legal` / `evaluate_encoded_batch_legal`（呼び出し側が合法手の label を渡し、その位置の logit だけを読む API）でだけ再利用します。全出力を返す `evaluate` / `evaluate_encoded_batch` は backend へ委譲します。既定の `PolicyStorage::FullPolicy` では、合法手の API も全出力のキャッシュをそのまま使います。

basic の batch 入力は、行の完全キーを保持し、再利用時は変化した特徴量だけを書き換えます。同じキーをキャッシュの照会と登録で共有します。

`InputBuffer::encode` は局面の完全入力を作り、読み取り専用の `EncodedInput` を返します。
`Evaluator::evaluate_encoded` が対応する backend では、cache miss の入力を再作成せず推論に使います。
未対応 backend は出力を変更せず `None` を返し、cache は encode 元の同じ局面を旧 `evaluate` へ渡します。
形式不一致や推論失敗はエラーを返し、旧 API では再試行しません。buffer を再 encode する前に view の使用を終えてください。
`CachedEvaluator` 自体の `evaluate_encoded` は未対応の `None` を返します。backend への直接転送は cache 照合と統計を迂回するため、cache を使う呼出し側は `evaluate` に局面を渡してください。

`ModelEvaluator::evaluate_values` は局面を最大 batch ごとに分け、手番側の期待スコアだけを返します。
`evaluate_with_policy_iter` は `IndexedParallelIterator<Item = &Position>` を受け、最大 batch 以下の
局面の value と policy を入力順に追記します。既存の slice 形式の `evaluate_with_policy` も利用できます。
並列 iterator は局面や参照の中間配列を作らず encode します。返す値は確率で、cp への変換は呼出し側で行います。

`InputBatchBuffer::new(format, capacity)` は同じ形式の平坦な入力配列を一度確保します。`push` で局面を encode するか、`push_encoded` で既存の完全入力を追加し、`view()` の `EncodedBatch` を `evaluate_encoded_batch` に渡します。value は局面数、policy は局面数 × 2187 要素を用意します。空の batch は空の出力で受理します。buffer を変更する前に view の使用を終えてください。

batch 推論への対応は `encoded_batch_capacity()` で確認します。`input_format()` の宣言だけでは batch 対応を意味しません。ORT backend は設定した最大 batch size まで対応し、全出力の shape と有限性を確認してから出力へコピーします。形式・容量・出力長の不一致と推論失敗はエラーになり、呼出し側の出力は変更しません。

cache を使う batch 呼出しは `CachedEvaluator::with_batch_capacity(inner, cache_mib, capacity)` で準備します。`cache_mib = 0` でも backend に入力形式と batch 対応の宣言を必要とします。全入力を照合し、miss だけを一度の backend 呼出しにまとめます。重複する miss の除去は行いません。全 miss 出力を検証してから要求順に cache 登録し、失敗時は cache と呼出し側の出力を保持します。`new()` は batch 領域を確保せず、従来の scalar API を使用します。

`CachedEvaluator::allocated_bytes()` は scalar cache の MiB 予算に含む領域です。追加の全出力 staging・miss 入力・key・索引は `CachedEvaluator::batch_allocated_bytes()` で別に確認できます。呼出し側が所有する入力領域は `InputBatchBuffer::allocated_bytes()` で確認でき、これらの wrapper の計数には含まれません。`CacheStats.requests` と `hits` は局面数、`nn_calls` は実際の backend 呼出し回数です。batch では `requests = hits + nn_calls` にはなりません。`nn_positions()` は backend に渡した局面数で、失敗した呼出しも計数します。`reset_stats()` と `clear()` はこれらすべてをリセットします。失敗時の `requests` は検証を通った試行局面数を含み、`hits` は正常に返した局面だけを数えます。

バッチ用の作業領域または推論スロットを使う場合、`batch_row_histogram()` は穴埋め前の行数と呼び出し回数の組を行数順に返します。回数が 0 の組は省きます。各行数に回数を掛けて足した値は `nn_positions()` と一致します。

既定 feature は GPU や ONNX Runtime に依存しません。`onnx` feature で ORT backend を利用できます。`ORT_DYLIB_PATH` に ONNX Runtime API 24 対応の共有ライブラリを指定してください。`OnnxConfig` の device が非負なら CUDA、負なら CPU を利用します。`gpu_provider` に `GpuProvider::DirectMl` を指定すると、非負の device を Windows の DirectML で実行します。TensorRT は明示的に選択し、engine cache は利用するモデルと実行環境に対応する場所へ保存してください。

`--features onnx,cuda-pinned-output` を指定すると、CUDA EP の policy と value の出力に pinned host memory を使います。既定は無効です。CPU と TensorRT は通常のホストメモリを使います。

`--features onnx,cuda-basic-single-row-session` を指定すると、基本 plane 入力の CUDA 推論で、1局面の呼び出しを専用セッションに分けます。最大バッチサイズが2以上の構成が対象です。初期化時にモデルをもう一度読み込むため、起動時間とメモリ使用量に影響します。ORT プロファイリングを有効にした構成では単一セッションを使います。

入力名・shape・dtype と出力の shape を検証し、value は有限な `[0,1]`、policy は有限な logits を要求します。value に sigmoid が既に適用されたモデルを使用してください。モデルの意味は shape だけでは判別できないため、取得元の仕様も確認してください。

SFEN ごとの特徴量、全合法手ラベル、推論出力を JSONL で取り出せます。

```bash
cargo build --release -p rshogi-dl --features onnx --example evaluate
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/evaluate /path/to/model.onnx 0 < positions.sfen
```

モデルの配布は含みません。モデルの取得・利用・再配布条件は各配布元で確認してください。

## 有限回数の性能計測

`benchmark` example は、SFEN の読み込み、evaluator の構築、warmup、反復処理の時間を分けて JSON に出します。標準入力は最大 1024 行・各行 4096 bytes で、空なら初期局面を使います。入力の解析は反復時間に含みません。`--iterations` は corpus 全体を回す回数、`--warmup` は測定前に回す回数です。各区間の要求数は最大 1000 万です。

```bash
cargo build --release -p rshogi-dl --example benchmark
target/release/examples/benchmark encode-tokens --iterations 10000 < positions.sfen
target/release/examples/benchmark cache-tokens --cache-mib 64 --iterations 10000 < positions.sfen

cargo build --release -p rshogi-dl --features onnx --example benchmark
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/benchmark onnx --model /path/to/model.onnx --device 0 --batch-size 8 --warmup 10 --iterations 100 < positions.sfen
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --iterations 100 < positions.sfen
target/release/examples/benchmark onnx-batch-cache --model /path/to/model.onnx --device 0 --batch-size 8 --cache-mib 64 --iterations 100 < positions.sfen
```

| mode | 計測対象 |
|---|---|
| `encode-basic` / `encode-tokens` | 基本特徴量 / token の作成のみ |
| `cache-basic` / `cache-tokens` | 安価な決定的合成 evaluator を使った cache 処理。NN 推論速度ではありません |
| `onnx` | 実モデルの入力作成・ORT 呼出し・CPU 出力取得。`--batch-size` は最大 256 |
| `onnx-cache` | 実モデルを包んだ cache 処理。batch size は 1 |
| `onnx-batch-cache` | 入力作成・batch cache 照合・miss の一括推論。`--batch-size` は最大 256 |

cache mode の `cold` は warmup 後に全 entry を消してから corpus を 1 回回した時間、`measured` は続けて corpus を反復した時間です。消去時間は含めません。corpus 内の同じ入力や hash 衝突によって hit/miss が変わるため、区間名だけで判断せず `cold_stats` / `measured_stats` の実要求数・backend 呼出し数・hit 数を確認してください。`--cache-mib 0` は cache を使わない対照です。scalar cache mode の `--reuse-encoded false` は encoded API への転送を止め、同じ binary で cache miss の旧経路と比較します。既定は `true` で、cache off や未対応 backend では効果がありません。

共通の既定値は `--iterations 100 --warmup 10 --batch-size 1 --cache-mib 64` です。ONNX mode の既定は `--device -1` (CPU)、`--cuda-tf32 true` で、`false` は CUDA TF32 を無効にします。ONNX mode の `--threads N` は ONNX Runtime が 1 つの演算の中で使うスレッド数（`OnnxConfig.intra_threads`、既定 1）で、指定したときだけ JSON に `threads` を出します。`onnx` / `onnx-batch-cache` の末尾 batch は corpus の残り件数になるため、指定した batch size で測るときは入力件数をその倍数にしてください。

`setup_seconds` は evaluator / buffer の構築時間、`input_seconds` は標準入力待ちと SFEN 解析時間です。`onnx-cache` / `onnx-batch-cache` のモデル読込時間は `model_setup_seconds` として別に出します。`measured.seconds` は同期した推論結果が CPU に返るまでを含む壁時計時間であり、GPU kernel 単独の時間ではありません。JSON の `checksum` は出力を消費するための値で、モデルの正当性や棋力の判定値ではありません。共有マシンの CPU 競合や GPU クロックの変動を含むため、同じ入力・build profile・実行条件で反復して比較してください。

`onnx-batch-cache` は入力 encode を反復時間に含め、再利用する全 buffer を時間計測前に確保します。`--cache-mib 0` でも同じ batch API を通ります。`cold_nn_positions` / `measured_nn_positions` は実際に backend へ渡した局面数、`batch_allocated_bytes` は wrapper の追加領域、`input_allocated_bytes` は呼出し側の入力領域です。

`model_probe` は最後の `encoded` 引数で借用入力の scalar API、`encoded-batch` で借用入力の batch API を検証できます。元の Position batch API が既定です。

```bash
cargo build --release -p rshogi-dl --features onnx --example model_probe
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded < positions.sfen
target/release/examples/model_probe /path/to/model.onnx 0 4 - false encoded-batch < positions.sfen
```

最後に `basic` または `tokens` を追加すると、入力形式を上書きして形式不一致の拒否も確認できます。

### 2 つの推論設定の出力差

`model_probe compare` は、標準入力の SFEN を基準 (reference) と対象 (candidate) の 2 つの設定で
推論し、出力差を JSON 1 行で出します。精度や実行先を変えたとき、モデルを変換し直したときに
同じ物差しで差を確かめる用途です。

```bash
target/release/examples/model_probe compare \
  --reference-model /path/to/model.onnx --reference-device 0 --reference-precision fp32 \
  --candidate-precision tensorrt-fp16 --tensorrt-cache /path/to/engine-cache \
  --batch-size 16 --max-legal-total-variation 0.01 --max-value-diff 0.005 --max-top-mismatches 0 < positions.sfen
```

| オプション | 既定 | 説明 |
|---|---|---|
| `--reference-model` | (必須) | 基準の ONNX |
| `--reference-device` | -1 | 基準の device。負は CPU、0 以上は CUDA の GPU 番号 |
| `--reference-precision` | `fp32` | `fp32` (CPU、または TF32 を切った CUDA)、`tf32` (CUDA の既定設定)、`tensorrt-fp16` |
| `--candidate-model` / `--candidate-device` | 基準と同じ | 対象の ONNX と device |
| `--candidate-precision` | `fp32` | 対象の精度 |
| `--batch-size` | 16 | 1 回の推論に渡す局面数の上限。末尾の batch は残りの局面数になる |
| `--tensorrt-cache` | なし | `tensorrt-fp16` の engine cache の保存先 |
| `--max-value-diff` / `--max-legal-total-variation` / `--max-policy-diff` / `--max-top-mismatches` | なし | 対応する量の上限。超えた項目があれば終了コード 1 |

| 出力 | 意味 |
|---|---|
| `value_max_abs` / `value_mean_abs` | value の絶対差の最大と平均 |
| `legal_total_variation_max` / `legal_total_variation_mean` | 合法手だけで softmax した確率の全変動距離の最大と平均 |
| `legal_top_mismatches` | 合法手の中で logit が最大の手が基準と違う局面数 |
| `policy_max_abs` | 2187 個の logits すべての絶対差の最大 (非合法手のラベルも含む) |
| `positions` / `positions_without_legal_moves` | 比べた局面数と、合法手が無く確率の比較から外した局面数 |
| `passed` / `failures` | 上限の判定と、超えた項目 |

局面は読みながら batch ごとに比べるので、局面数に上限はありません。2 つの設定を同時に
読み込むため、GPU のメモリは 2 モデル分を使います。2 つの設定が同じとき、SFEN が不正なとき、
出力に非有限の値があるときはエラーで終了します。`tensorrt-fp16` は token 入力のモデルが対象です。

`model_probe` の `parallel` は順序付き並列 iterator API、`values` は value-only API を使います。`values` は最大 1024 局面を `MAX_BATCH` ごとに推論し、JSON の `policy` は空配列になります。これらの mode に入力形式の上書きは指定できません。

## TensorRT エンジンの事前作成

`tensorrt_engine` example は token 形式と基本形式のモデルで 1 行と最大 batch の推論を行います。
条件別ディレクトリにある空でない `.engine` を、セッションが生成または再利用し得た候補として標準出力に表示します。
各行の `new` は新規、`updated` はサイズまたは更新時刻の変化、`existing` は実行前からある候補を表します。
既存の候補だけでもその旨を表示して成功します。個々のファイルが推論に使われたかは特定できません。
モデルの読み込みが終わるまでは、モデルファイルを差し替えないでください。

```bash
cargo build --release -p rshogi-dl --features onnx --example tensorrt_engine
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/examples/tensorrt_engine /path/to/model.onnx 0 16 /path/to/engine-cache --per-configuration
```

引数は `MODEL DEVICE MAX_BATCH CACHE_DIR` の順です。最初の 3 個には USI の `DNN_Model`・`Device`・`DNN_Batch_Size` と同じ値を渡します。
事前作成では常に条件別キャッシュを使います（`--per-configuration` は省略可）。
対局時は `TensorRTCacheDir` に同じ `CACHE_DIR` を指定し、`TensorRTCachePerConfiguration=true` にします。
外部の重みファイルだけを差し替えたときは別の `CACHE_DIR` を使ってください。
`--cuda-graph` は `TensorRTGraph=true`、`--timing-cache` は `TensorRTTimingCache=true`、
`--context-memory-sharing` は `TensorRTContextMemorySharing=true`、`--layer-norm-fp32` は
`TensorRTLayerNormFP32=true` に対応します。エンジンは条件が違うと作り直しになるので、対局で使う設定と
揃えてください。GPU が複数あるときは `DEVICE` ごとに 1 回ずつ実行します。

`--cuda-graph` を付けると、通常のエンジンに加えて、行数を `MAX_BATCH` に固定した CUDA Graph 専用エンジンも事前作成します。専用エンジンは別のサブディレクトリに保存するため、以前に作ったエンジンは CUDA Graph 用には使われず、初回に作り直します。

`ModelEvaluator::with_tensorrt_graph` は、基本形式（float / u8）と token 形式で、
最大 batch 専用の CUDA Graph セッションを使います。TensorRT、CUDA 12 runtime、2 以上の batch 上限が必要です。
埋めた後の実行幅が最大 batch に満たないときは通常の TensorRT セッションで実行します。`ModelOptions::pad_to_graph` を有効にすると、
先頭の局面を複製して最大 batch まで埋め、実局面の policy と value だけを返します。
`ModelOptions::min_batch` でも最小実行幅を指定できます。追加の TensorRT batch プロファイルと CUDA Graph の併用はエラーになります。

入力を自分で固定幅まで埋める場合は、`onnx::FixedBatchRunner<T, N>::new` に設定、モデルオプション、入力形式、
方策を受け取るかどうか、builder の最適化レベル（`None` または `Some(0)`〜`Some(5)`）を渡します。
基本形式は `<f32, 2>` または詰めていない `<u8, 2>`、token 形式は `<i64, 1>` または `<u8, 1>` を使います。
方策を受け取らない設定では、値だけを出力するモデルも使えます。
`run` は固定幅の入力スライスの配列と実際の行数を受け取り、実際の行だけを転送・検証してコールバックに渡します。
幅ごとにセッションを作り、CUDA Graph の capture が終わるまで各セッションを直列に実行してください。
実行を担当するスレッドで捕捉を済ませ、その後は別のスレッドに移さずに使うことを推奨します。
固定幅のエンジンはキャッシュ内で可変幅のものと分け、行数と最適化レベルごとに保存します。

## policy 出力の検査方式

ONNX policy 出力の有限性検査は既定で 64 要素ずつ走査し、異常値を含むブロックで打ち切ります。
`policy-validation-reduction` feature を有効にすると、異常値がある場合も検査対象全体を走査します。
利用する場合は build 時に `--features onnx,policy-validation-reduction` を指定してください。

## forward の区間診断

`inference-diagnostics` feature は `Evaluator::inference_timings()` に固定長・Copy の累積 snapshot を
追加します。ORT backend、ModelEvaluator、CachedEvaluator に対応し、未対応 evaluator は None です。
feature を付けない build では、追加の timer・counter・snapshot API はコンパイルされません。

```bash
cargo build --release -p rshogi-dl --features onnx,inference-diagnostics --example benchmark
target/release/examples/benchmark onnx-cache --model /path/to/model.onnx --device 0 --cache-mib 64 --warmup 10 --iterations 100 < positions.sfen
```

`InferenceTimings` は evaluator 構築以降の `forward_calls`、`forward_failures`、`positions` と、
`InferenceStage` 順の7区間の `calls`・`errors`・`nanoseconds` を保持します。calls は区間へ入った数で、
入力 bind の個々の API 呼出し数ではありません。positions は失敗した forward の局面も含みます。
各値は u64::MAX で飽和します。`checked_since(before)` で同じ evaluator の snapshot 差分を取り、
counter が逆行した場合は None を返します。cache の clear / reset_stats はこの累積値をリセットしません。

| 区間 | 含む処理 |
|---|---|
| tensor_refs | 入力 TensorRef の構築と、u8 モデル用の入力変換 |
| binding_setup | 出力 MemoryInfo と binding の構築 |
| input_bind | 全入力の bind |
| output_bind | 全出力の bind |
| run_binding | ORT run_binding と出力取得 wrapper |
| output_validation_copy | forward 内の shape・有限性検査と出力 copy |
| cleanup | 出力・binding・MemoryInfo・入力 TensorRef の解放 |

basic / token の Position、value-only、順序付き並列 iterator、encoded scalar、encoded batch は同じ形式ごとの forward を計測します。
入力 encode・token の i64 への変換・cache 照合・scalar adapter の追加 copy・モデル読込は含みません。
forward に入る前の引数エラーと空 batch も計数しません。forward 内の Result エラーは失敗区間と
その時点までに構築した resource の cleanup を記録します。copy 前の shape・有限性検査は維持します。

benchmark の `inference_timings.warmup` / `cold` / `measured` は各既存区間の前後 snapshot の差分です。
cache hit だけなら forward の増分は0です。未対応 evaluator は null、独立した cold 区間が無い
`onnx` mode の cold も null で、診断のための追加 forward は実行しません。

全区間は同期や転送を含み得る壁時計時間です。input/output bind を純粋な host 処理時間と扱わず、
run_binding や ORT の Node profile を GPU kernel 単独の時間とも扱わないでください。timer 自体の費用も
あるため、診断 build の時間と通常 build の時間を同じものとして比較しないでください。

Unix で ONNX feature を有効にした example は、推論 session の解放と stdout/stderr の flush 後にプロセスを終了し、ORT の process-global な終了処理を回避します。実行エラーや flush 失敗は非0で終了します。

### 基本形式の推論を単体で測る

`inference_call` は平手から固定 seed で合法手を選び、実局面の符号化済み batch を用意します。
5 回のウォームアップ後、指定回数の forward を反復し、各区間と呼び出し全体の平均を µs で出します。
局面生成と符号化は計測前に一度だけ行い、別の値として出します。ORT と CUDA・TensorRT のライブラリは
`ORT_DYLIB_PATH` と `LD_LIBRARY_PATH` で指定してください。

```bash
cargo build --release -j 4 -p rshogi-dl --features onnx,inference-diagnostics --example inference_call
target/release/examples/inference_call /path/to/model.onnx /path/to/trt-cache 80 500 --capacity 128
```

第2引数をキャッシュ先にすると GPU 0 で TensorRT FP16 と CUDA EP を使います。
`--capacity` は最大推論幅を指定し、省略時は実行幅と一致します。既定では 1 から最大幅までを
1 つの TensorRT 最適化プロファイルで扱います。`--capacity 96 --profiles 16,32,48,64` なら、
1–16、17–32、33–48、49–64、65–96 行の範囲に分かれ、それぞれの最適幅は範囲の上限です。
モデル読み込み時に範囲ごとにセッションを作り、推論時は入力行数に合うセッションを選びます。
上限は正の整数を重複なしの昇順で指定し、すべて `--capacity` 未満にします。Rust API では
`OnnxConfig::tensorrt_batch_profiles` を設定します。この設定は基本形式の TensorRT モデル専用です。
`TensorRTBatchProfiles` の各範囲（末尾の最大バッチまでの範囲を含む）について、推論スロットごとに
個別の TensorRT セッションを作ります。読み込み時間と GPU メモリ使用量は範囲数 × `InferenceSlots` に応じて増えます。
第2引数を `cpu` にすると CPU で動きます。
`--compare /path/to/reference.onnx` を追加すると、同じ実行プロバイダーの単一プロファイルで参照モデルを読み込み、
2 組の同一幅 batch で value と policy のビット一致と最大絶対差を出します。既定ではビット不一致をエラーにします。
FP16 カーネル間の差を許容するには `--compare-tolerance` に最大絶対差の許容値を指定します。
`--profile /path/to/prefix` を使う実行では ORT profile を保存し、ノードごとの EP 配置を確認できます。
通常の計測と profile 取得は別の実行に分けてください。`--profile` と `--profiles` は併用できません。

u8 形式を比較するには、リポジトリのルートで以下を実行します。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py /path/to/model.onnx /path/to/model-u8.onnx
```

元モデルの計算と出力は保ち、入力を `input1_u8`（`[N,62,9,9]`）と `input2_u8`（`[N,57,1,1]`）に置き換えます。
Cast で f32 に戻し、持駒と王手の plane は Expand で 9×9 に広げます。
TensorRT で使う場合は、この Cast/Expand を含むグラフ全体を TensorRT EP で実行する想定です。
TensorRT はこの前処理に対応しています。グラフが分割され、動的形状の中間テンソルが TensorRT EP の入力になると、
セッションの構築に失敗することがあります。
1 局面の入力は 38,556 B から 5,079 B になり、エンジンは ONNX の入力型から経路を選びます。
変換には ONNX IR 4 以上と既定ドメインの opset 8 以上が必要です。

`--packed` を付けると、二値の plane を 1 要素 1 bit に詰めた入力にします。

```bash
uv run python/rshogi-dl/scripts/compact_basic_onnx.py --packed /path/to/model.onnx /path/to/model-packed.onnx
```

入力はいずれも uint8 の `input1_packed`（`[N,628]`、盤上の 62 plane を plane・升の順に下位ビットから詰めたもの）と
`input2_packed`（`[N,8]`、持駒と王手の 57 plane を 1 plane 1 bit で詰めたもの）で、1 局面あたり 636 B です。
グラフの先頭で Cast・Mul・Floor・Sub・Reshape・Slice・Expand を使って f32 の plane に戻すので、
元モデルと同じ値の入力で計算します。BitShift は使いません。変換の条件は u8 形式と同じです。
