# rescore_psv — PSV の評価値の付け直しと子局面の生成

PSV（PackedSfenValue）の局面を再評価し、評価値を付け直した PSV または評価値だけのファイルを作ります。ONNX モデルの指し手の確率を使って、子局面も別の PSV に書き出せます。HCPE の評価値を付け直すときは [rescore_hcpe](rescore_hcpe.md) を使います。

## クイックスタート

大量の局面を GPU でまとめて処理するには、基本 plane 形式の ONNX モデルと TensorRT FP16 を使います。初回は [セットアップ](#セットアップ) を済ませてください。

```bash
export ORT_DYLIB_PATH=~/lib/onnxruntime-linux-x64-gpu-1.24.2/lib/libonnxruntime.so
export LD_LIBRARY_PATH=~/lib/TensorRT-10.11.0.33/lib:~/lib/cudnn-linux-x86_64-9.8.0.87_cuda12-archive/lib:~/lib/onnxruntime-linux-x64-gpu-1.24.2/lib:/usr/local/cuda/lib64${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}

cargo build --release -p tools --bin rescore_psv

./target/release/rescore_psv \
  --input "$SHOGI_DATA/teachers/shard_*.bin" \
  --output-dir "$SHOGI_DATA/teachers/rescored" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/DL_suisho.onnx" \
  --onnx-tensorrt \
  --onnx-tensorrt-cache trt_cache/DL_suisho \
  --onnx-eval-scale 600
```

- 入力と同名のファイルが出力先にできます。入力のパターンはシェルが展開しないように引用符で囲みます。
- **TensorRT では `--onnx-tensorrt-cache` をモデルごとに分けて指定してください。** 初回のエンジン作成には数十秒〜数分かかります。省くと毎回作り直します。キャッシュは重みの違いを見分けないので、モデルを差し替えたら [キャッシュの更新](#キャッシュの更新) が要ります。
- `完了`（ログでは `ETA`）は完了予定の時刻です。`Ctrl-C` で中断したら入力・モデル・設定を変えずに同じコマンドを実行します。完了したファイルを飛ばし、途中のファイルは既存の出力を入力と照合してから追記します。条件を変えるときは新しい出力先を指定してください。

## オプション

表に示す `--score-clip`・`--onnx-batch-size`・`--target-fv-scale` の範囲を守ってください。通常の CLI では、範囲外の値をすべて起動時に検出できるとは限りません。

### 入出力と並列処理

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input FILES...` | 必須 | 入力 PSV。複数のパスや glob を並べても、繰り返して指定してもよい |
| `-o`、`--output-dir DIR` | 必須 | 再評価した PSV を入力と同じ名前で書くディレクトリ |
| `--out-scores` | off | `--dlshogi-onnx-model` 単独または NNUE 静的評価で評価値だけを書く。ほかの評価方式・葉の処理・展開・行の除外・入力削除とは併用不可 |
| `-t`、`--threads N` | `0` | 内蔵 NNUE・深さ指定・`--dlshogi-onnx-model` の CPU 処理スレッド数。0 は自動（利用できる論理コア数）。拡張 plane と外部エンジンには効かない |
| `--limit N` | `0` | 入力ファイルごとの処理件数の上限。0 は無制限。正の値は `--out-scores` と併用不可 |
| `--score-clip N` | `10000` | 評価値を ±N に収める（0〜32767） |
| `--skip-in-check` | off | 王手の局面を再評価の出力から除く。`--out-scores` と併用不可 |
| `--delete-input` | off | ディスク節約のため、処理を終えて主出力が空でないファイルごとに入力を削除する。`--out-scores` と併用不可 |
| `-v`、`--verbose` | off | 内蔵 NNUE・深さ指定の探索・外部エンジンでエラーの詳細を表示する。外部エンジンでは評価値が返らなかった局面も表示する。ONNX 直接推論には効かない |

### ONNX の直接推論

| オプション | デフォルト | 説明 |
|---|---|---|
| `--dlshogi-onnx-model PATH` | — | 基本 plane（57ch）または stm-tokens-v1 / v2 のモデル。`--onnx-model`・`--engine`・`--use-qsearch`・`--search-depth` と排他 |
| `--onnx-model PATH` | — | 拡張 plane（86ch）のモデル。`aobazero-onnx` が必要。ほかの評価方式・葉ラベル・`--out-scores` と排他 |
| `--onnx-batch-size N` | `1024` | 1 回で推論する行数。1 以上を指定する |
| `--onnx-gpu-id LIST` | `0` | GPU 番号（0 以上、カンマ区切り、重複可）。CPU で推論するときは `-1` だけを指定する |
| `--onnx-sessions N` | `2` | GPU 1 つあたりのセッション数（1〜4）。CPU では常に 1 |
| `--onnx-tensorrt` | off | TensorRT で FP16 推論する。GPU が必要 |
| `--onnx-cuda-graph` | off | [CUDA Graph](#cuda-graph) で推論する。`--dlshogi-onnx-model`・`--onnx-tensorrt`・GPU が必要 |
| `--onnx-tensorrt-cache DIR` | — | TensorRT のエンジンを保存するディレクトリ |
| `--onnx-eval-scale X` | `600.0` | 期待スコアを cp に換算する係数（正の有限値）。bullet-shogi の `--scale` に合わせる |
| `--onnx-draw-ply N` | `0` | 拡張 plane の手数特徴に使う引き分け手数。0 は調整なし |
| `--ort-profile PREFIX` | — | 最初のセッションの推論内訳を JSON 1 ファイルに保存する（上限 100 万件）。全入力が完了済みのときやエラー終了時は保存しない |

### 子局面と葉局面

| オプション | デフォルト | 説明 |
|---|---|---|
| `--expand-output-dir DIR` | — | ONNX の指し手の確率から子局面を作る。主出力と別の場所が必要。葉ラベル・`--out-scores` と排他 |
| `--expand-threshold X` | `10.0` | 合法手の確率がこの値を超えたら展開する（%、0 < X ≤ 100 の有限値）。ジョブ定義の下限は 0 だが、展開時に 0 は指定できない。展開しないときは無視 |
| `--expand-skip-parent-in-check` | off | 親局面が王手なら展開しない |
| `--expand-skip-child-in-check` | off | 王手の子局面を展開先に書かない |
| `--expand-links` | off | 子局面ごとの親の行番号・手のラベル・確率を `<子局面のファイル名>.links` に書く。`--expand-output-dir` が必要 |
| `--qsearch-leaf-label` | off | 元の局面に葉の評価値を付ける。`--nnue` と `--dlshogi-onnx-model` が必須。葉置換用の `--apply-qsearch-leaf`・展開・`--out-scores` と排他 |
| `--qsearch-leaf-replacement-output DIR` | — | 葉に置き換えた PSV も書く。`--qsearch-leaf-label` が必須。`--output-dir` とは別のディレクトリを指定する |

### 内蔵 NNUE と探索

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | — | 内蔵 NNUE のモデル。外部エンジンも ONNX も使わないときと葉ラベルで必須 |
| `--fv-scale N` | `0` | 内蔵 NNUE の FV_SCALE。0 は自動、正の値で上書き。`--engine` と排他。ONNX での上書きは葉探索だけ |
| `--ls-bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks で必須。`kingrank9`・`progresskpabs`・`progresskpabsq16` |
| `--ls-progress-buckets N` | — | 進行度方式で必須。学習時の振り分け数（1 以上、格納数以下）。`kingrank9` では指定不可 |
| `--ls-progress-coeff PATH` | — | 進行度係数。振り分け数が 2 以上なら必須。`kingrank9` では指定不可 |
| `--allow-routing-buckets-mismatch` | off | 互換用。指定の有無にかかわらず格納数を超えるとエラー |
| `--use-qsearch` | off | 静的評価の代わりに静止探索を使う。王手では静的評価。`--search-depth`・外部エンジン・ONNX・`--out-scores` と排他 |
| `--apply-qsearch-leaf` | off | 内蔵 NNUE で王手でない局面を静止探索の葉に置き換える。深さ指定では警告して無視。葉ラベル・`--out-scores` と排他 |
| `--max-ply N` | `16` | 静止探索の最大深さ（葉探索を含む） |
| `--search-depth N` | — | αβ 探索の深さを正の手数で指定する。0 以下では最大深さ（246 手）が上限。`--use-qsearch`・外部エンジン・ONNX・`--out-scores` と排他 |
| `--emit-bestmove` | off | 最善手を YaneuraOu の PSV 形式（A）で `move16` に書く。`--search-depth` が必要 |
| `--hash-mb N` | `64` | 深さ指定のときのスレッドごとの置換表の大きさ（MiB） |
| `--max-nodes N` | `0` | 深さ指定のときの 1 局面のノード数上限。0 は無制限。目安は 100 万〜1000 万 |
| `--max-time N` | `0` | 深さ指定のときの 1 局面の時間上限（ミリ秒）。正の値で制限し、0 以下では無制限。目安は 1000〜10000 |
| `--source-fv-scale N` | `24` | 内蔵 NNUE の評価・探索の出力を換算する倍率の分子 |
| `--target-fv-scale N` | `24` | 同じ倍率の分母。0 は指定しない |

### 外部 USI エンジン

| オプション | デフォルト | 説明 |
|---|---|---|
| `--engine PATH` | — | USI エンジンの実行ファイル。ONNX・`--use-qsearch`・`--search-depth`・`--fv-scale`・`--out-scores` と排他 |
| `--engine-nodes N` | `1` | `go nodes N` を送る。0 は `go depth 1` |
| `--engine-threads N` | `1` | 並列に動かすプロセス数（ジョブ定義では 1 以上。通常の CLI では 0 を 1 に補正）。深層学習なら VRAM に応じて 2〜4、NNUE なら CPU コア数までが目安 |
| `--usi-option Name=Value` | — | エンジンに送る設定。繰り返し可。[出力パスの保護](#出力パスの保護) にある名前と値の制約に注意 |
| `--engine-timeout N` | `600` | 応答待ちの秒数を受け取るが、実装では使わず、時間で打ち切らない |

### ほかのプログラムから呼ぶとき

| オプション | デフォルト | 説明 |
|---|---|---|
| `--describe-json` | off | 単独で指定する。引数や実行機能の説明を JSON で出す |
| `--validate-only` | off | 出力を作らずに引数と実行計画を検査する |
| `--job-status-file PATH` | — | 進みと終了状態を記録するファイル。入力や資源、出力先と分ける |
| `--job-stop-file PATH` | — | 停止を要求するときに作るファイル。状態ファイルや入出力と分ける |

## セットアップ

クイックスタートでは NVIDIA GPU と CUDA Toolkit 12.x を使います。ONNX Runtime・cuDNN・TensorRT はすべて CUDA 12 系のビルドでそろえます。TensorRT が要るのは `--onnx-tensorrt` を付けるときだけです。

| コンポーネント | バージョン | 備考 |
|---|---|---|
| ONNX Runtime GPU | 1.24.2 | ort crate 2.0.0-rc.12 対応版。CUDA 12 ビルドを使う |
| cuDNN | 9.x (9.8.0.87) | ORT GPU 版の依存 |
| TensorRT | 10.x (10.11.0.33) | ORT 1.24.2 は `libnvinfer.so.10` を要求 |

ort 2.0.0-rc.12 はリリース候補版です。安定版に移るときは対応表を確認してください。

```bash
mkdir -p ~/lib
wget https://github.com/microsoft/onnxruntime/releases/download/v1.24.2/onnxruntime-linux-x64-gpu-1.24.2.tgz
tar xzf onnxruntime-linux-x64-gpu-1.24.2.tgz -C ~/lib/
wget https://developer.download.nvidia.com/compute/cudnn/redist/cudnn/linux-x86_64/cudnn-linux-x86_64-9.8.0.87_cuda12-archive.tar.xz
tar xf cudnn-linux-x86_64-9.8.0.87_cuda12-archive.tar.xz -C ~/lib/
wget https://developer.nvidia.com/downloads/compute/machine-learning/tensorrt/10.11.0/tars/TensorRT-10.11.0.33.Linux.x86_64-gnu.cuda-12.9.tar.gz
tar xzf TensorRT-10.11.0.33.Linux.x86_64-gnu.cuda-12.9.tar.gz -C ~/lib/
```

[クイックスタート](#クイックスタート) の環境変数を `.bashrc` などに追加します。ONNX Runtime は実行時に読み込むので、ビルド時にライブラリは不要です。推論時に `ORT_DYLIB_PATH` が無いとエラーになります。`LD_LIBRARY_PATH` は依存ライブラリの検索に使います。TensorRT を使わなければそのパスは省けます。GPU 指定時には起動時に CUDA を確認し、使えない場合は CPU に切り替えずに止まります。

### Windows と GPU の設定

同じバージョンの Windows 版を使い、`LD_LIBRARY_PATH` の代わりに `PATH` に追加します。ONNX Runtime は CUDA 12 版を選びます（`cuda13` 版は使いません）。

[ONNX Runtime](https://github.com/microsoft/onnxruntime/releases/download/v1.24.2/onnxruntime-win-x64-gpu-1.24.2.zip)/
[cuDNN 9](https://developer.download.nvidia.com/compute/cudnn/redist/cudnn/windows-x86_64/cudnn-windows-x86_64-9.8.0.87_cuda12-archive.zip)/
[TensorRT 10.11](https://developer.nvidia.com/downloads/compute/machine-learning/tensorrt/10.11.0/zip/TensorRT-10.11.0.33.Windows.win10.cuda-12.9.zip)

```powershell
$env:ORT_DYLIB_PATH = "$HOME/lib/onnxruntime/lib/onnxruntime.dll"
$env:PATH = "$HOME/lib/TensorRT/lib;$HOME/lib/cudnn/bin;" + $env:PATH
```

RTX 5090（Blackwell、sm_120）でもこの構成を使えます。キャッシュには `TensorrtExecutionProvider_..._fp16_sm120.engine` などができます。

### テレメトリ

Microsoft 配布の Windows 版 ONNX Runtime は、既定でモデルのメタデータや推論回数などを送ります。`rescore_psv`・`expand_psv_from_policy`・`book_rescore`・`label_bench_dl`・`policy_rollout_psv`・`yardstick_label` は最初のセッションを作る前にこの送信を無効にします。無効にできなければモデルを読まずにエラーで止まります。ONNX Runtime 以外の通信が無いことまでは保証しません。

## ビルド

既定の `dlshogi-onnx` で基本 plane 形式（dlshogi 配布モデルと互換）と stm-tokens-v1 / v2 が使えます。拡張 plane 形式も使う場合は `aobazero-onnx` を追加します。

```bash
cargo build --release -p tools --bin rescore_psv
cargo build --release -p tools --features aobazero-onnx --bin rescore_psv  # 拡張 plane 形式も使う場合
```

### 単一構成の build

既定の `nnue-arch` は汎用実装と 1536x15x32・1536x15x64・2304x15x64、5 種の FT の静的実装を含み、対応する拡張なしの LayerStacks を静的に読みます。PSQT・Threat・effect bucket・
`ls_bucket=` 指定、別の寸法、prepacked、architecture override は汎用実装を使います。別の寸法は `--features layerstacks-<サイズ>` の追加でも静的に読めます。`<サイズ>` の中央の数は shortcut を除いた数で、実寸法との対応は [NNUE 対応表](../../../docs/nnue-supported-architectures.md#layerstacks) を参照してください。NativeBackend の読み込みログに `NNUE LayerStack implementation=static|dynamic` を出します。

1 つの構成の NNUE だけでリスコアするなら、その構成の静的な実装だけを入れたビルドがさらに速くなります。単一構成のビルドでは、既定にない寸法や PSQT・Threat つきのモデルも静的に読めます。rshogi-core の NNUE の評価・探索を直接呼ぶほかのツール (`gensfen` の NativeBackend、`rescore_hcpe`、`yardstick_label`、`label_bench_positions`、`preprocess_psv`) も `--bin` を替えて同じ指定でビルドできます。`--no-default-features` で ONNX のモードも外れるので、ONNX も使うビルドには `dlshogi-onnx` を足します。

`--no-default-features` を付けて、その構成の feature だけを指定します。各軸の slot は 1 つずつ選びます。`--target-dir` を分けると、既定のビルドと並べて置けます。

| 構成 | feature |
|---|---|
| HalfKX (HalfKP / HalfKA 系) | `rshogi-core/halfkx-arch,rshogi-core/halfkx-activation-<crelu\|screlu\|pairwise>,ft-<FT>` |
| LayerStacks | `rshogi-core/layerstack-arch,layerstacks-<サイズ>,ft-<FT>`、拡張があれば `nnue-psqt` / `nnue-threat` を足す |

`<FT>` は `halfkp` / `halfka_split` / `halfka_merged` / `halfka_hm_split` / `halfka_hm_merged`、`<サイズ>` には `1536x15x32` などのビルド名のサイズを指定します。中央の数は shortcut を除いた活性化出力数を表します。モデルの実寸法との対応は [NNUE 対応表](../../../docs/nnue-supported-architectures.md#layerstacks) を参照してください。`layerstack-arch` はサイズと FT の slot が無いとビルドエラーになります。ビルドに含まれない構成の NNUE は読み込み時にエラーになります。

```bash
# HalfKP 256x2-32-32 CReLU（水匠5 など）
cargo build --release -p tools --bin rescore_psv --target-dir target/rescore-halfkp \
  --no-default-features \
  --features rshogi-core/halfkx-arch,rshogi-core/halfkx-activation-crelu,ft-halfkp
# LayerStacks HalfKA_hm 1536x15x32、拡張なし
cargo build --release -p tools --bin rescore_psv --target-dir target/rescore-ls1536 \
  --no-default-features \
  --features rshogi-core/layerstack-arch,layerstacks-1536x15x32,ft-halfka_hm_merged
```

上の 2 つのビルドでは、水匠5 と progresskpabs の LayerStacks のモデルを深さ 9 の探索でリスコアした出力が、既定のビルドと byte 単位で一致しました。`gensfen` も同じ feature のビルドで、progresskpabs の LayerStacks 1536x16x32 のモデルと同じ seed の対局から、既定のビルドと同じ教師局面を出しました（並列の対局では出力の順が変わるので、局面の集合で比べました）。ほかの構成で同じ値になることは試験していないので、教師を作る前に少数の局面で既定のビルドと出力を比べてください。

HalfKX は rshogi-core の preset edition (`rshogi-core/edition-halfkp-crelu` など、`cargo xtask list-editions` で一覧) を指定しても同じビルドになります。

静的 LayerStacks を直接読む診断ツール (`bench_nnue_eval` 等) も同じ構成でビルドするときは、LayerStacks の行の `rshogi-core/layerstack-arch` を tools の `layerstack-arch` に替えます。preset に足すときは、tools の `layerstack-arch` と、preset と同じサイズ・FT の slot を tools の feature
(`layerstacks-<サイズ>` / `ft-<FT>`、`rshogi-core/` を付けない) で指定します。サイズは shortcut を除いた数え方に従います。実寸法との対応は [NNUE 対応表](../../../docs/nnue-supported-architectures.md#layerstacks) を参照してください。

## ONNX モデルを選ぶ

`--dlshogi-onnx-model` は、基本 plane 形式の float32 特徴量モデルに加え、
stm-tokens-v1 / v2 の ONNX モデルを受け付けます。
`--onnx-gpu-id 0` は CUDA EP、`--onnx-gpu-id -1` は CPU EP を使います。
`--onnx-tensorrt` を付けると、基本 plane 形式とトークン形式を TensorRT EP (FP16) で推論します。
TensorRT では端数のバッチも `--onnx-batch-size` 行で推論します。既定では plane 形式の余った行をゼロで埋め、
トークン形式ではバッチの先頭行をコピーします。どちらも埋めた行の推論結果は使いません。
`--onnx-model` は拡張 plane 形式（AobaZero、`input2` が 86ch）を受け付けます。

### CUDA Graph

`--dlshogi-onnx-model` を使うコマンドに、例えば `--onnx-gpu-id 0 --onnx-tensorrt --onnx-cuda-graph --onnx-batch-size 128` を加えます。Linux または Windows で CUDA 12 が必要です。バッチサイズは 2 以上にします。`--onnx-model` と `--ort-profile` は併用できません。

基本 plane は f32、u8、ビット詰めの u8 に対応します。トークンは stm-tokens-v1（i64）と stm-tokens-v2（u8）を使えます。どの形式でも、端数はバッチの先頭行を複製して埋め、実際の行だけを出力します。方策を CPU に転送するのは `--expand-output-dir` を指定したときだけです。展開しない場合はトークン形式でも `output_policy` と `rshogi.policy_format` を両方省いたモデルを使えます。

`--onnx-tensorrt-cache DIR` を指定すると `DIR/fixed-rows<行数>/provider-level/` にエンジンを保存します。通常の TensorRT 推論とは別のエンジンを使うため、評価値に丸めの差が出ることがあります。完了マーカーと評価値ファイルの中断マーカーでは、CUDA Graph の有無と有効時の行数を照合します。途中の PSV に追記するときはこれらを照合できないため、設定を変える場合は出力先を分けてください。

### 評価値だけを出すモデル

基本 plane 形式では `output_policy` とそれだけに使うノードを除けます。TensorRT で指し手の確率を計算する時間と GPU から CPU への転送を省けます。このモデルで `--expand-output-dir` を指定するとエラーになります。次の例では ONNX の Python パッケージを使います。

```bash
uv run --with onnx python -c "import onnx.utils as u; u.extract_model('m.onnx', 'm_value.onnx', ['input1', 'input2'], ['output_value'])"
```

### トークン形式の入出力

`stm-tokens-v1` には次の入出力と metadata が必要です。batch 軸は動的、または
`--onnx-batch-size 1` の場合のみ固定 1 を受け付けます。

| 項目 | 契約 |
|---|---|
| 入力 | `tokens`: int64 `[batch, 96]` |
| 出力 | `output_policy`: float32 `[batch, 2187]`、`output_value`: float32 `[batch, 1]` |
| policy metadata | `rshogi.policy_format=direction-destination-2187-v1` |
| value metadata | `rshogi.value_format=stm-expected-score-sigmoid-v1` |

`rshogi.input_format` が `stm-tokens-v2-attacks`・`stm-tokens-v2-position`・
`stm-tokens-v2-attacks-position` のモデルも受け付けます。出力・policy と value のメタデータ・バッチ軸の条件は v1 と共通です。入力は u8 の `tokens: [batch, W]` で、
96 個の token の後ろに形式に応じて局面全体の特徴やマスごとの利き・当たりの特徴が続きます
（並びは [rshogi-dl-usi の README](../../rshogi-dl-usi/README.md) を参照）。局面全体の特徴は
512 手で引き分け・27 点法の既定の規則で作り、引き分けまでの手数には PSV の `game_ply` を使います
（`--qsearch-leaf-label` でも元局面の手数を使います）。

`output_value` は手番側の期待スコア（0〜1 の有限値）です。追加の sigmoid は掛けず、0.001〜0.999 に収めてからロジットに変換し、`--onnx-eval-scale` を掛けます。`--score-clip` を適用した値を i16 で記録します。展開時の `output_policy` には有限なロジットが要ります。
`--qsearch-leaf-label` は葉局面を token 化し、葉と元局面の手番が異なる場合は元局面側へ
スコアを反転します。`--qsearch-leaf-replacement-output` と policy 展開も同じ出力契約を使います。

入力 token バッファ、pinned メモリ、ORT セッションは全入力ファイルで使い回します。
複数 GPU・複数セッション、入力順の書き出し、端数バッチ、中断・再開、評価値ファイルの
保護も plane 形式と同じです。metadata や token 化が不正なモデル・局面はエラーで止まります。
既存の PSV に追記するときは、照合範囲の入力を復号できなければ出力を変更する前に停止します。局面を構築できるかどうかも照合時に調べるのは `--skip-in-check` を指定した場合だけです。

### キャッシュの更新

- TensorRT FP16 は CUDA の FP32 より約 2.5〜2.8 倍速い一方、評価値に平均約 12 cp の差が出ました（FP16 がやや高め）。厳密に FP32 が要るときは `--onnx-tensorrt` を外します。計測では TensorRT の FP32 は初期化に時間がかかり、CUDA より遅くなりました。
- 初回に作ったエンジンは次回から再利用します。端数を埋めるので入力件数だけでは作り直しません。`--onnx-batch-size` の変更で入力形の範囲を広げるときは、最初に 1 回作り直します。
- キャッシュの照合にはモデルのファイル名やグラフの入出力・ノード名などを使います。重みだけを変更すると古いエンジンで推論してしまいます。差し替えるときはキャッシュを使う全実行を止め、CUDA Graph 用のサブディレクトリも含めて、該当する `*.engine` と `*.profile` を消してください。

### 多数のファイルをまとめて処理する

数十〜数百ファイルはクイックスタートのように glob でまとめて渡します。実在するファイルはそのまま使い、各パターンに一致するファイルが無ければエラーになります。パスをソートし重複を除いて順に処理します。Windows のコマンドラインの上限（32,767 文字）を避けられ、小さいファイルごとにセッションやバッファを作り直す時間も省けます。長時間の実行には `nohup` や `tmux` を使えます。GPU の温度が上がって止めたときも同じ条件で再開できます。

外部重みを使う場合は、本体（約 150 KB の例）と `.onnx.data`（数十 MB）を同じディレクトリに置きます。ONNX Runtime は本体からの相対パスで読みます。完了マーカーとセッションが照合するのは本体のパス（リンクの解決先）・サイズ・更新時刻だけです。外部重みだけの変更は検出できないので、確実に再開を判定するには重みを内包したモデルを使ってください。

実行中は本体も外部重みも変更しないでください。ファイルの処理中に本体の変更を検出すると、中断時も含めて主出力だけを空にし、エラーで止まります。展開・葉置換の途中出力は残ることがありますが、完了マーカーがないため、同じ設定で再実行するとその入力の全出力を作り直します。終了時に本体が見つからないと出力を空にできないので、その入力ファイルに対応する出力を消してから再実行します。TensorRT のキャッシュも更新してください。

### 複数 GPU で推論する

```bash
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/shard_*.bin" --output-dir "$SHOGI_DATA/teachers/multi_gpu" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" --onnx-gpu-id 0,1 \
  --onnx-tensorrt --onnx-tensorrt-cache trt_cache/model
```

GPU ごとに既定で 2 本、上の例では計 4 本のセッションを作ります。番号が 1 つならその GPU だけを使います。`0,0` のように番号を重ねると GPU 0 に `--onnx-sessions` の 2 倍のセッションを作れます。動作を確認したのは GPU 1 台で番号を重ねた場合です。GPU 0 以外や実機での複数 GPU は未確認です。

- 空いたセッションが次のバッチを取ります。出力は通し番号順なので、遅い GPU の後ろに結果がたまります。速度差がおよそ 3 倍以上だと、全セッション数の 2 倍のバッチでバッファが埋まり、速い GPU も待ちます。
- バッチの担当は実行ごとに変わります。出力順は一定ですが、複数 GPU で出力の値が一致するかは未確認です。特に機種が違うと TensorRT のエンジンや CUDA のカーネルが異なり、最下位ビットが変わりえます。再現性が要るときは GPU を 1 つにします。
- エンジンキャッシュは共有できます。ファイル名に compute capability が入るので（例 `..._fp16_sm86.engine`）、世代が違うと別々に作ります。同じ compute capability の GPU は最初の GPU が作ったエンジンを読みます。同じ compute capability でも機種やメモリ量が違う場合、TensorRT は共有を推奨していません。読めなければ GPU ごとに実行とキャッシュの場所を分けます。
- GPU 使用率が上がらないときは `RESCORE_PHASE_TIMING=1` で `build` の割合を確認します。基本 plane やトークン形式で CPU の特徴量作成に時間がかかるときは `--threads` を調整します。
- `--ort-profile` は最初の GPU の最初のセッションだけを記録します。ジョブ定義と事前検証では指定先をディレクトリとして扱いますが、実行時には指定したパスをそのまま ONNX Runtime に渡し、JSON ファイル名の接頭辞として使います。

## 王手の局面を教師から除く

```bash
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/*.bin" --output-dir "$SHOGI_DATA/teachers/filtered" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" --skip-in-check
```

詰み・詰めろ・王手放置が混じり評価が安定しにくい局面を除いて、学習のノイズを減らします。ONNX では王手でも推論を行い、書き出しだけを省きます。その分の推論時間はかかりますが、王手の割合は通常 1 桁 % です。

## ポリシー展開（`--expand-output-dir`）

1 回の ONNX 推論で評価値と指し手の確率を求め、親局面の再評価と子局面の生成を同時に行います。

```bash
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/parents" \
  --expand-output-dir "$SHOGI_DATA/teachers/expanded" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" \
  --expand-threshold 10.0
```

- 合法手の中で softmax を取り、確率が指定値を超えた手の子局面だけを入力と同名の PSV に書きます。指定値と等しい手は含みません。`game_ply` は親の手数に 1 を足します（上限で止まります）。`score`・`move16`・`game_result` は 0 なので、評価値が要るときは子局面をもう一度 `rescore_psv` に通してください。
- 展開先の王手の扱いは `--expand-skip-parent-in-check` と `--expand-skip-child-in-check` で指定します。主出力の `--skip-in-check` とは独立です。
- 子局面がどの親のどの手から出たかを残すときは `--expand-links` を付けます。形式は [親と手の対応表](#親と手の対応表--expand-links) を参照してください。
- 展開結果をさらに展開するときも、各回の入力・主出力・展開先を別々のディレクトリにします。出力先が重なったり入力を上書きしたりする指定は起動時にエラーになります。

### 親と手の対応表（`--expand-links`）

展開先に `<子局面のファイル名>.links` を作り、子局面の PSV と同じ順に 1 件 16 バイトで書きます。N 件目の対応表は N 件目の子局面のものです。値はリトルエンディアンです。

| バイト位置 | 型 | 内容 |
|---|---|---|
| 0〜7 | u64 | 親の行番号。入力 PSV での 0 始まりの位置 |
| 8〜11 | u32 | 手のラベル（0〜2186）。`output_policy` の列の番号で、手番側から見た移動先と、移動方向・成り・打つ駒の種類の組を表す |
| 12〜15 | f32 | 合法手の中で softmax を取った確率（0〜1） |

子局面を `--out-scores` で評価すると、スコアの並びも子局面と同じになります。対応表と合わせれば「親・手・手を指した後の評価値」の組になり、指し手ごとの値を出すモデルの教師に使えます。

```bash
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/parents" \
  --expand-output-dir "$SHOGI_DATA/teachers/expanded" --expand-links \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx"

./target/release/rescore_psv --input "$SHOGI_DATA/teachers/expanded/data.bin" --output-dir "$SHOGI_DATA/teachers/child_scores" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" --out-scores
```

- 子局面の評価値は子の手番側から見た値です。親の手番側の値にするには符号を反転します。
- 行番号は入力 PSV の位置です。`--skip-in-check` で主出力から除いた行や、壊れていて読み飛ばした行も数えるので、そのときは主出力の行とは一致しません。
- `--expand-links` を外して作り直すとき、完了マーカーの無い古い `.links` が展開先に残っていれば起動時にエラーになります。消すか、`--expand-links` を付けてください。
- 子局面のファイルを並べ替えたり重複を除いたりすると対応が崩れます。加工する前に組にしてください。

## 静止探索の葉の評価値を元の局面に付ける

NNUE で静止探索を行い、読み筋の末端（葉）を ONNX で評価します。王手なら葉を探さず元の局面を評価します。

```bash
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/*.bin" --output-dir "$SHOGI_DATA/teachers/rescored_leaflabel" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" \
  --nnue "$SHOGI_DATA/nnue/suisho5.bin" \
  --qsearch-leaf-label
```

- 葉で手番が変わったときは符号を反転して元の局面に記録します。基本 plane とトークン形式を使えます。拡張 plane では葉の特徴量に元の手数が混ざるため使えません。指し手の確率も葉のものなので、元の局面からの展開とは併用できません。
- `--qsearch-leaf-replacement-output DIR` を加えると、葉に置き換えた PSV も別の場所に同時に作れます。葉を探索した局面では、`--apply-qsearch-leaf` で置換してから ONNX で再評価した結果とビット単位で一致します。両方の教師を別々に作る場合の半分の計算で済みます。[葉局面のレコード](rescore_psv-internals.md#葉局面のレコード) も参照してください。

実行中は葉探索用の NNUE（`--nnue`）と進行度係数（`--ls-progress-coeff`）を差し替えないでください。葉探索には起動時のデータを使いますが、完了マーカーには各ファイルの処理終了時に読み取った情報を記録するため、古い条件の出力を新しい条件で再利用するおそれがあります。差し替えた場合は新しい出力先で作り直してください。

## 内蔵 NNUE で評価する

CPU だけで軽く処理するには静的評価を使います。以下の例では評価方法ごとに出力先を分けています。

```bash
# 静的 NNUE 評価（CPU のみ、最軽量）
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/static" --nnue "$SHOGI_DATA/nnue/nn.bin"

# 格納 9、振り分け 8 で学習した LayerStacks の例
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/layerstacks" --nnue "$SHOGI_DATA/nnue/ls.bin" \
  --ls-bucket-mode progresskpabs --ls-progress-buckets 8 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress.bin"

# qsearch 評価
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/qsearch" --nnue "$SHOGI_DATA/nnue/nn.bin" --use-qsearch

# depth 指定探索（探索スコアでラベル付け）
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/search" --nnue "$SHOGI_DATA/nnue/nn.bin" \
  --search-depth 8 --max-nodes 1000000 --threads 16
```

`--search-depth 0` でも最大深さまで探索する設定になります。既定では時間にもノード数にも制限がないため、必要に応じて `--max-time` や `--max-nodes` を指定してください。上限で反復が途中で止まると、最後に完了した反復の評価値を書きます。

`--fv-scale N` は内蔵 NNUE の静的評価、qsearch（葉探索を含む）、深さ指定の探索に適用します。
構成ごとの既定値と学習時の値が違う場合は学習時の値を指定します。外部エンジンでは `--usi-option FV_SCALE=14` のように渡します。

出力の換算は評価値に `--source-fv-scale` を掛けて `--target-fv-scale` で割ります。既定は 24 ÷ 24 で換算しません。24 から 16 なら 1.5 倍です。nnue-pytorch でも通常は cp をそのまま使えます。

### LayerStacks の振り分け

`--ls-bucket-mode`・`--ls-progress-buckets`・`--ls-progress-coeff` は LayerStacks 専用です。ほかの NNUE にどれか一つでも指定するとエラーになります。

ヘッダに `ls_bucket=` がある場合は振り分けの 3 引数をすべて省略します。
それ以外の LayerStacks では `--ls-bucket-mode` が必須です。`progresskpabs` と `progresskpabsq16` は
`--ls-progress-buckets` に学習時の数（1 以上、格納数以下）を指定し、2 以上なら `--ls-progress-coeff` も指定します。
格納 9、振り分け 8 なら bucket 0〜7 を使います。`kingrank9` は格納 9 専用で進行度の引数を受け付けません。
指定した数が格納数より少ない場合は、互換オプションの有無にかかわらず両方の数を警告に表示します。
`--validate-only` は重みを読まず、ヘッダで判定できる格納数超過や振り分けの競合を検出します。

振り分けの方式と進行度係数は [LayerStacks の対応表](nnue-routing.md)、組み合わせと入力エラーの扱いは [起動時の設定条件](nnue-routing.md#起動時の設定条件) を参照してください。

## 外部 USI エンジンで評価する

内蔵の評価器で扱えないモデルを使うときは、対応する USI エンジンに局面を渡します。

```bash
# 外部 USI エンジン（DL 系エンジン等）
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/data.bin" --output-dir "$SHOGI_DATA/teachers/usi" \
  --engine /path/to/usi_engine --engine-nodes 100000 --engine-threads 2 \
  --usi-option "DNN_Model=model.onnx"
```

`--engine-nodes 0` は `go depth 1` を送ります。深さ指定に対応しないエンジンには
正の `--engine-nodes`（既定値は 1）を使ってください。ウォームアップでは平手初期局面で `go nodes 1` を 2 回送ります。TensorRT の初回ビルドは長くかかることがあります。`--engine-timeout` を指定しても応答待ちは時間で打ち切られません。

`bestmove` までに整数として読めた最後の `score cp` または `score mate` を使います。`mate` は正なら 30000、それ以外は −30000 です。値が無いときは `bestmove resign` なら −30000、それ以外はエラー件数に加えて行を飛ばします。出力時には `--score-clip` が効きます。

`--engine` の応答に `info string Error:` で始まる行があれば、初期化・ウォームアップ・局面評価を
失敗として停止します。そのエンジンの後続応答を別局面の評価に使わず、エラーが起きた
処理単位（最大 100 万件）のラベルを書き出しません。それまでの処理単位の出力は残る場合があります。
`--delete-input` も実行しません。

プロセスの終了などで通信に失敗した局面はエラーに数え、再試行せずに出力から除きます。そのプロセスがまだ着手していない局面だけを残りのエンジンに割り当て直します。処理が完了して主出力が空でなければ、行が欠けていても `--delete-input` で入力全体が削除されます。全プロセスが終了したらエラーで止まり、`--delete-input` を付けてもその入力は残します。

## 評価値だけを書き出す

```bash
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/*.psv" --output-dir "$SHOGI_DATA/teachers/scores" \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" --out-scores
```

```bash
# NNUE 静的評価でも同じ形式で書き出す（LayerStacks の振り分けを指定）
./target/release/rescore_psv --input "$SHOGI_DATA/teachers/*.psv" --output-dir "$SHOGI_DATA/teachers/scores_nnue" \
  --nnue "$SHOGI_DATA/nnue/ls.bin" --ls-bucket-mode progresskpabs --ls-progress-buckets 9 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress.bin" --out-scores
```

`--out-scores` では元の PSV と行を対応させるため、入力は 40 バイトの倍数でなければエラーになります。基本 plane またはトークン形式の直接推論と、NNUE の静的評価のどちらか 1 つを使います。復号や局面の構築に失敗した場合は、その処理単位を書き出す前に止まります。

## 出力の読み方

### PSV と評価値ファイル

- PSV は 1 件 40 バイトです。`move16` を保つときは `padding` 全体を保ちます。最善手の記録・葉への置換・子局面の生成で `move16` を書き換えると、探索木標本を示すビット 1 だけを残し、二重ラベルのビット 0 を消します。標本の印が消えた出力を作り直すには、元の PSV と新しい出力先を指定します。
- `<入力名>.scores.i16` は元の入力件数のちょうど 2 倍のバイト数です。0 から数えて i 件目の評価値は、先頭から i × 2 バイトの位置にあるリトルエンディアンの i16 です。推論・符号変換・上限の適用は通常の PSV と同じで、各レコードの `32..34` バイトを順に抜き出した結果とビット単位で一致します。

### 進みと完了予定

```
全体 38%  3.84M/10.00M  (shard 2/4)  8,300/s  残り 00:12:40  完了 06/22 14:43
└ shard_003  52% ███████████░░░░░░░░░  523.5k/1.00M
```

上段は全体、下段は処理中のファイルです。単一ファイルでは 1 段です。時刻は `MM/DD HH:MM` で表示します。[ログの形式](rescore_psv-internals.md#進捗表示) も参照してください。

レコードの処理でエラーがあった場合は、ファイルごとの `Note:` 行に件数が表示されます。通常の plane 形式で PSV を出力する場合、次のどちらもエラーに数えます。

- 復号できない行は読み飛ばします。そのために進みが 100% に届かなくても、ほかの有効な行の再評価結果には影響しません。
- 復号後に局面を構築できなかった行は、特徴量をゼロのまま推論し、結果を出力に残します。その行の[葉置換出力](rescore_psv-internals.md#葉局面のレコード)の局面は保証できません。

## 中断と再開

`Ctrl-C` で止めると、書き出した結果は入力順に残ります。NNUE の静的評価・静止探索で PSV を出力する場合は、未評価の行より後の結果も残ることがあるため、再実行時にそのファイルを先頭から作り直します。処理途中のファイルには完了マーカーを書きません。同じ出力先には複数のプロセスから同時に書かないでください。

| 出力 | 完了の判定 | 途中のファイル |
|---|---|---|
| ONNX の PSV | `<出力名>.done` の設定と各出力サイズが一致 | 通常は入力と照合して追記。展開・葉ラベル・葉置換の併用時は全出力を作り直す |
| ONNX または NNUE の `--out-scores` | `.done` の設定と出力サイズが一致 | `.in-progress` の条件が一致するときだけ追記 |
| NNUE・深さ指定・外部エンジンの PSV | 出力が 40 バイトの倍数で、入力全件以上のレコードがある | ファイルの先頭から作り直す |

最後の行は出力の大きさだけで判断します。評価関数・振り分け・`--fv-scale`・探索条件を変えたら出力先も変えてください。`--limit` や `--skip-in-check` で件数が減ると再実行のたびに作り直します。

`--delete-input` は処理済みとして飛ばした入力や、停止要求を検出した時点で処理中の入力を削除しません。主出力が空、存在しない、またはサイズを取得できない場合も入力を残します。処理が完了して主出力が空でなければ、`--limit` で件数を制限していても入力全体を削除します。

### マーカーがあるとき

完了済みの入力ファイルは飛ばします。読み取れた `.done` の設定やサイズが違うと、古い展開先・対応表・葉置換先のファイルを削除することがあり、対象の出力をすべて空にして再生成します。壊れて読めない `.done` はエラーになります。

照合するのは入力とモデルのパス・サイズ・更新時刻、処理件数、評価値の換算や上限などです。GPU 番号やセッション数は記録しないため、それだけ変えても完了分は再利用し、追記できる出力は続きから書きます。作り直すなら新しい出力先を使うか、該当する出力と `.done`、評価値ファイルでは `.in-progress` も消します。[記録する項目と互換性](rescore_psv-internals.md#完了マーカー) を参照してください。

### ONNX の PSV に追記するとき

`.done` が無い途中の PSV には評価条件の記録がありません。入力・モデル（外部重みを含む）・`--onnx-eval-scale` などの設定が同じか分からないときも、新しい出力先を使ってください。

入力を先頭から読み、`--skip-in-check` の除外を反映して、評価値以外の全項目を照合します。plane 形式では復号できない行を飛ばしますが、復号後に局面を構築できなかった行は通常の PSV 出力に残り、照合にも使います。トークン形式では復号に失敗すると照合を中止します。`--skip-in-check` を指定した場合は、局面の構築に失敗しても中止します。一致すれば末尾の 40 バイト未満の端数を切り捨てて追記します。局面や `padding` などが違うと追記せずに止まります。

### 評価値ファイルに追記するとき

開始時に `<入力名>.scores.i16.in-progress` に実行条件を記録します。`.done` と同じ `key=value` 形式で、未完了を示すために主出力のサイズを 0 と記録します。再開時にこの記録から照合するのは実行条件（fingerprint）だけです。中断時は `.in-progress` を残し、完了時に入力全件との対応を再確認して `.done` を書き、`.in-progress` を消します。

- 条件が一致すると、既存のバイト数を 2 で割った件数分だけ入力を飛ばして再開します。サイズが奇数バイトの場合や、既存の件数が入力件数を超える場合はエラーになります。出力自身の更新時刻は照合しません。
- 記録が無い、壊れている、条件が違う場合はサイズにかかわらず最初から作ります。実行中に入力やモデルの変更を検出した場合も完了扱いにせず、次の実行で作り直します。

## メモリと再現性

全モードで局面を順に処理するため、ピークメモリは入力局面数に依存しません。数十億局面のファイルでも分割せずに使えます。

- ONNX は GPU 1 つでセッション数・スレッド数を変えてもビット単位で一致した例があります。ファイルのまとめ方を変えたときの一致は CPU と、DL水匠・ONNX Runtime 1.24.2・RTX 3080 Ti の CUDA および TensorRT 10.16 FP16 で確認しています。TensorRT では同じ作成済みエンジンを使ってください。初回作成や再作成で最下位ビットが変わることがあります。
- 深さ指定ではスレッドごとに置換表（`--hash-mb` で指定した MiB 数）に加え、履歴・評価キャッシュなどに約 160 MB が要ります。置換表だけの合計が 4 GiB を超えると警告します。256 局面ごとに探索状態を初期化するため、スレッド数を変えても出力は一致します。`--hash-mb`・深さ・`--max-nodes` を変えると結果が変わりえます。時間で打ち切る `--max-time` では再現できません。
- 外部エンジンは担当局面の履歴を持ち越します。再現には、それ自体が決定的に動くエンジン（内部スレッド数 1 など）を使い、入力順・`--engine-threads`・ほかの設定を固定して、再割り当てが起きないようにします。

### GPU の設定を選ぶ

DL水匠と TensorRT FP16 で 100 万局面を測った例です。バッチは 512〜2048 でほぼ同じ速さでした。256 以下にすると遅くなり、セッション 1 本では差がさらに開きました。

| GPU | バッチ 256 以下の速度低下 | セッションを 1 本から 2 本にしたときの速度向上 |
|---|---|---|
| RTX 3080 Ti | 3% | 13〜36% |
| RTX 5090 | 10〜15% | 3〜10% |

- 既定の 1024 行・2 本から始めます。転送と計算を重ねるとバッチの大きさによる差も縮まります。電力上限に達すると 3 本以上にしても伸びません。3080 Ti の 2 本ではピークの VRAM が 1024 行で約 1.5 GiB、2048 行で約 1.7 GiB でした。
- GPU・モデル・推論方式ごとに数十万局面で 512・1024・2048 の pos/s を比べます。上の計測ではバッチサイズやセッション数によらず SHA-256 が一致しましたが、一般の保証は無いので再現性が要るときは設定を固定します。
- CPU 側の特徴量バッファは全セッション数の 2 倍のバッチを保持します。基本 plane は 1 局面 9,639 個の f32（約 38 KiB）で、既定の設定で GPU 1 台では計約 150 MiB です。CPU 推論やメモリを節約する場合は 256・512 行も試します。重いモデルなら特徴量作成は推論中に進むので、基本 plane やトークン形式で軽いモデルと高速 GPU を使い、CPU が追いつかない場合に `--threads` を増やします。

## ほかのプログラムから呼ぶ

`--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` が使えます。形式は
[ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。

- **検証（`--validate-only`）**　引数どうしの関係、入力の展開（glob）、出力先の衝突を、ディレクトリも
  マーカーも作らずに調べます。重みや係数の読み込みを伴う検査、外部エンジンの起動、ONNX の
  実行環境、マーカーと今のモデルの照合は実行時の検査で、`deferred_checks` に載ります。
- **`plan.outputs`**　ファイルごとの出力（先頭 1000 件まで）と出力ディレクトリを載せます。
  `on_existing` は、通常の PSV 出力で大きさが入力を満たしている既存ファイルが `skip`、それ以外は
  `overwrite` です。`--out-scores` と ONNX モードは、モデルを読むまで飛ばすか作り直すかが決まらないので
  `overwrite` と書きます。
- **続きからの実行**　`capabilities.resume.mode` は `rerun` です。[中断と再開](#中断と再開) の条件で再実行します。
- **進み**　段は `rescore` の 1 つで、単位はレコード（全ファイルの合計が分母）です。飛ばしたファイルと
  続きから書くときの済みの分は `skipped` に入り、`current` は扱っているファイルの名前です。`metrics` の
  `files_total`・`files_finished` はファイルの数です。
- **止めたとき**　停止要求ファイルは Ctrl-C と同じ扱いで、終了コードは 0 のままです。完了と停止は
  状態ファイルの `outcome` で見分けます。扱っていたファイルの出力は途中までの内容で残り（通常の PSV
  出力は次の実行で最初から作り直し、マーカーを使う出力はマーカーに従う）、`artifacts` の出力
  ディレクトリは `complete: false`、`resumable` は `true` です。全ファイルを終えていれば、停止要求が
  届いていても `completed` です。
  ただし ONNX の全 PSV 出力の続きで、既存の出力を入力と照らしている間に止めると、Ctrl-C のときと同じく
  エラーで終わります（終了コードは 0 以外、`outcome` は `stopped`）。
- **状態ファイル・停止要求ファイルの置き場**　入力、評価関数・係数・エンジン・モデルのファイル、
  出力ディレクトリとその配下（マーカーを含む）には置けません。引数の検査より前に確かめ、重なっていれば
  何も書かずにエラーで終わります。

## 出力パスの保護

入力・主出力・展開先・葉置換先は分け、別の入力で同じファイル名を使わないでください。開始前に全入力・指定した NNUE・進行度係数・ONNX 本体・外部エンジンを、全出力と `.done`・`.in-progress`・各 `.tmp`、古いマーカーが削除対象にしている出力と照合します。

- 同じパス、出力のシンボリックリンク、ハードリンク（Windows を含む）、大小文字だけが違う同一ファイルは拒否します。後の出力が先の入力に重なる場合や、同じ入力を別表記で指定して出力が重なる場合も、既存出力を変更する前に止まります。
- Windows では未作成の出力も正規化して Unicode の小文字、次に大文字に変換し、一致すれば大小文字を区別するディレクトリでも拒否します。Unicode で表せない出力名も使えません。ファイルシステムの変換表とは異なりうるため、実在するファイルはハンドルでも照合します。
- マーカーに書くパスは UTF-8 で表せるものにし、`=` と改行を避けてください。
- 外部エンジンの `--usi-option` は名前と値の前後の空白を除きます。独立した単語の `name`・`value` は使えません。資源の指定では途中の空白も半角スペース 1 つにします。エンジンの実行ファイルと同じディレクトリに `engine_options.txt` があるとエラーで止まります。[外部エンジンの資源](rescore_psv-internals.md#外部エンジンの資源) に照合範囲をまとめています。
- 他プロセスが保護対象を消して検査できないときは止まります。並行した置換を防ぐロックや処理開始後の巻き戻しはありません。拒否時に新しい空ファイルが残る場合があります。ONNX の外部重み・プロファイル JSON・TensorRT キャッシュは保護対象外なので別の場所に置きます。

## うまくいかないとき

| エラーメッセージ | 原因 | 対処 |
|---|---|---|
| `ORT_DYLIB_PATH environment variable is not set` | 環境変数未設定 | `ORT_DYLIB_PATH` に `libonnxruntime.so` のパスを設定 |
| `ORT_DYLIB_PATH is set to '...' but the file does not exist` | パスが間違っている | ファイルパスを確認 |
| `ONNX Runtime environment was configured before telemetry could be disabled` | テレメトリを無効にする前に ONNX Runtime の環境が作られた（ツールの不具合） | issue で報告する |
| `CUDAExecutionProvider is NOT available` | CPU 版ランタイムを使っている | GPU 版ランタイムをダウンロードして `ORT_DYLIB_PATH` を修正 |
| `libcudnn.so.9: cannot open shared object file` | cuDNN が見つからない | cuDNN 9 をインストールし `LD_LIBRARY_PATH` に追加 |
| `CUDA EP registration failed` | CUDA/cuDNN のバージョン不一致等 | CUDA Toolkit・cuDNN のバージョンを確認 |
| `TensorRTExecutionProvider is NOT available` | TensorRT が見つからない | `libnvinfer.so.10` のあるディレクトリを `LD_LIBRARY_PATH` に追加 |
| `--onnx-tensorrt requires a GPU` | TensorRT と CPU モードの併用 | `--onnx-gpu-id` を 0 以上に設定 |
| `Got invalid dimensions for input: input2` 等 | モデルの特徴量形式が不一致 | 基本 plane 形式（57ch）は `--dlshogi-onnx-model`、拡張 plane 形式（86ch）は `--onnx-model` を使う |
| `--expand-output-dir requires ONNX mode` | NNUE/USI モードで expand 指定 | ONNX モードを使う |
| `--expand-threshold must be a finite value in (0.0, 100.0]` | 範囲外 / NaN / inf | 有限値かつ `0 < v <= 100` を指定 |
| `--onnx-eval-scale must be a positive finite value` | 0 以下 / NaN / inf | 正の有限値（通常 600.0）を指定 |
| `... must point to different directories` | 出力系ディレクトリの同一指定 | 別ディレクトリを指定 |
| `--qsearch-leaf-replacement-output requires --qsearch-leaf-label` | replacement のみ指定 | `--qsearch-leaf-label` を併用 |
| `Output path is a symlink` | 既存出力が symlink（リンク先を問わず truncate を拒否） | symlink を削除するか別ディレクトリを使う |
| `Output path resolves to input file` | 出力が入力または明示資源の同一実体（hardlink を含む） | 別ディレクトリを指定 |
| `Output paths resolve to the same file` | 本体・マーカー・削除対象の出力先が重複 | 衝突する出力先や古いマーカーの参照先を確認 |
| `... path contains '='` / `non-UTF-8 characters` | マーカー非対応のパス文字 | パスをリネーム（`v1.0=alpha` → `v1.0-alpha` 等） |
| `All engine processes have failed` | 外部エンジンが全プロセス終了 | エンジンのログ / `--usi-option` を確認 |
| `Cannot align` / `PSV padding mismatch` | 追記先と入力が一致しない | 入力を確認し、新しい出力先を指定する |

ONNX は正常終了時に出力と完了マーカーを書き終えてから即時終了します。エラー終了時にはまれに `corrupted double-linked list`（終了コード 134）が出るので、それより前の標準エラー出力を確認してください。

## 関連資料

- [rescore_hcpe](rescore_hcpe.md) — HCPE 教師の再評価（NNUE の深さ指定）
- [psv_to_hcpe3](psv_to_hcpe3.md) — PSV から学習用 HCPE3 / HCPE への変換
- [rescore_psv-internals.md](rescore_psv-internals.md) — 完了マーカーとレコードの仕様、再現条件
- [psv-utils](https://github.com/KazApps/psv-utils) — 同等機能の Python ツール
