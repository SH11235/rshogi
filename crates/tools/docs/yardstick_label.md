# yardstick_label — 検証用の HCPE に探索値や静的評価を付ける

棋譜から作った固定の検証局面に、NNUE の探索または ONNX の静的評価でラベルを付けます。保存教師値と実際の勝敗も残すので、[yardstick_score](yardstick_score.md) で探索の深さ、USI パラメータ、モデルの違いを同じ局面で比較できます。`yardstick_score` は入力ファイルごとにラベルと保存教師値の勝率尺度を別々に較正し、分類別に両者の WDL logloss と実結果に対する符号一致率を出します。ラベルと保存教師値の一致度は、勝率の平均絶対誤差と評価値の順位相関で確認できます。

## クイックスタート

```bash
mkdir -p runs/yardstick
cargo run --release -p tools --bin yardstick_label -- \
  --in "$SHOGI_DATA/teachers/floodgate_2025_val_r3000.hcpe" \
  --out runs/yardstick/labels.jsonl \
  --nnue "$SHOGI_DATA/nnue/model.bin" --fv-scale 28 \
  --depth 12 --nodes 0 --threads 0 --limit 100 --source floodgate
```

- 例はヘッダに `ls_bucket=` のある LayerStacks（1536、HalfKaHmMerged、Threat 無し）で先頭 100 件を試します。全件には `--limit 100` を外し、深さを比べるときは `--nodes 0` にします。
- 検証局面は学習用の教師や対局の互角局面に混ぜないでください。特に Floodgate を学習に使ったモデルでは重複を除いてください。同じ局面で学習と採点をすると、実力以上に WDL の精度が高く見えます。

## オプション

### 入出力

| オプション | デフォルト | 説明 |
|---|---|---|
| `--in PATH` | 必須 | [38 byte HCPE 形式](hcpe-format.md)（cshogi HuffmanCodedPosAndEval） |
| `--out PATH` | 必須 | 採点用の JSONL（入力順）。`--capture-depths` 指定時は深さが 1 件でもファイル名の基準 |
| `--source STR` | — | HCPE に無い出典を補うラベル（例 `floodgate`） |
| `--limit <usize>` | `0` | 先頭から処理する最大件数（0 は全件） |

### NNUE の探索

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | — | NNUE モデル。`--onnx-model` を省くと必須 |
| `--fv-scale <i32>` | `0` | FV_SCALE。0 以下はヘッダから自動判定、1 以上で上書き（Threat・none 系は 28） |
| `--ls-bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks で必須。`progresskpabs`・`progresskpabsq16`・`kingrank9`（格納数 9 限定、`--ls-progress-buckets`・`--ls-progress-coeff` は指定不可） |
| `--ls-progress-buckets <usize>` | — | `ls_bucket=` の無い LayerStacks で進行度方式を使う場合に必須。学習時の振り分け数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度方式の係数（USI の `LS_PROGRESS_COEFF`）。`ls_bucket=` の無い LayerStacks で進行度方式を使い、振り分け数が 2 以上なら必須 |
| `--depth <i32>` | `12` | 探索深さの上限（0 以下は無制限）。ノード数と同時に無制限にはできない |
| `--nodes <u64>` | `0` | ノード数の上限（0 は無制限）。深さと先に達した方で停止し、最後に完了した反復の評価値を使う |
| `--hash-mb <usize>` | `128` | スレッドごとの置換表（MiB）。局面ごとに作り直すので大きくしすぎない |
| `--spsa-params PATH` | — | 各探索に適用する `.params`（USI の `SPSAParamsFile` と同じ CSV）。省略時はエンジンの既定値。`rshogi-core/fixed-search-params` を付けた[係数を固定したビルド](../../../docs/build.md#探索係数を固定して速くする-fixed-search-params)では、焼き込んだ値と違う係数を警告して無視する |
| `--threads <usize>` | `0` | 局面を並列に処理するスレッド数（0 は利用可能な CPU 数） |
| `--capture-depths LIST` | — | 正の深さをカンマ区切りで指定。最大値で `--depth` を上書き。`--onnx-model` と併用不可 |

### ONNX の静的評価

| オプション | デフォルト | 説明 |
|---|---|---|
| `--onnx-model PATH` | — | 基本 plane または `stm-tokens-v1` のモデル。既定で有効な `dlshogi-onnx` が必要 |
| `--onnx-tensorrt` | off | TensorRT（FP16）を使う。GPU が必要 |
| `--onnx-tensorrt-cache DIR` | — | TensorRT のエンジンキャッシュの保存先。ONNX モードで `--onnx-tensorrt` を省くと、警告を出してこの指定を無視します |
| `--onnx-batch-size <usize>` | `1024` | 1 回で推論する最大局面数（1 以上） |
| `--onnx-gpu-id <i32>` | `0` | CUDA デバイス番号。負なら CPU（例 `--onnx-gpu-id=-1`） |
| `--onnx-eval-scale <f32>` | `600` | 勝率から cp への変換尺度（正の有限値） |

## NNUE のモデルを選ぶ

評価関数の構造に合うビルドを使います。既定の LayerStacks のサイズには `layerstacks-1536x15x32`・`layerstacks-1536x15x64`・`layerstacks-2304x15x64` が含まれます。 1024 など他のサイズや Threat モデルを使うときは `--no-default-features` と対応するサイズを指定します。

```bash
# 1536 HalfKaHmMerged none（既定 feature でビルド可）
cargo build -p tools --bin yardstick_label --release

# Threat モデル（例: 1024x15x32 / 1536x15x32 の Threat）は nnue-threat と LayerStacks のサイズを明示
cargo build -p tools --bin yardstick_label --release \
  --no-default-features \
  --features layerstacks-1536x15x32,nnue-threat,ft-halfka_hm_merged
```

LayerStacks のヘッダに `ls_bucket=` があれば振り分けの指定をすべて省きます。無ければ学習時と同じ方式を指定します。進行度方式では 1 bucket のときだけ係数を省けます。両玉の相対段で選ぶ `kingrank9` では進行度の引数を指定するとエラーになります。HalfKP など LayerStacks 以外では振り分けを指定しないでください。設定の不足や競合はエラーになります。

方式ごとの条件と入力エラーの扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

### 複数の深さを一度に比べる

深さ 9・12・15 を別々に探索する代わりに、深さ 15 までの反復深化で途中の値を取り出せます。指定した深さはツールが昇順に並べ、重複を除きます。次は振り分けの指定がヘッダに無い 1024x15x32 の Threat モデルの例です。上のビルドのサイズを `layerstacks-1024x15x32` に変えてください。

```bash
target/release/yardstick_label \
  --in "$SHOGI_DATA/teachers/floodgate_2025_val_r3000.hcpe" --out runs/threat1024_floodgate.jsonl \
  --nnue "$SHOGI_DATA/nnue/threat-full-1024-400.bin" --fv-scale 28 \
  --ls-bucket-mode progresskpabs --ls-progress-buckets 8 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress_hao_full_cuda.e1.bin" \
  --capture-depths 9,12,15 --nodes 0 --threads 0 --source floodgate
# → runs/threat1024_floodgate_{d9,d12,d15}.jsonl
```

`--capture-depths` を指定すると、深さが 1 件でも拡張子の前（拡張子がなければ末尾）に `_d<深さ>` が付きます。詰みなどで探索が早く終わった場合、未到達の深さには取得できた最も深い反復の評価値と詰み判定を使います。

この例の出力は `runs/threat1024_floodgate_d9.jsonl`・`_d12.jsonl`・`_d15.jsonl` の 3 ファイルです。N 通りの深さを最も深い探索 1 回分の費用で測れます。各探索に同じ時間がかかる場合の目安は個別実行の約 1/N です。

`--nodes 0` なら途中の値も単独でその深さを指定した場合とビット単位で一致します。ノード制限があると予算を共有して値が変わりうるので、`--depth` を変えて個別に実行してください。

## ONNX で静的評価する

Threat を使う NNUE と使わない NNUE、DL水匠などを同じ尺度で比較できます。NNUE でのビルド条件は [label_bench_positions](label_bench_positions.md)、ONNX の実行環境は [label_bench_dl](label_bench_dl.md) と共通です。

既定のビルドで DL水匠などの value head を 1 回通し、同じ局面の NNUE 探索と比較できます。NNUE の構造に依存せず、探索用の指定は無視します。`--spsa-params` があると警告し、`--capture-depths` はエラーになります。出力は 1 ファイルです。

CPU では CPU 対応の ONNX Runtime、既定の CUDA（FP32）では GPU 版と CUDA・cuDNN、TensorRT ではさらに TensorRT が要ります。下は 1.24 系を想定した GPU の例です。モデルの指定方法やメタデータは [ONNX モデルの入力](onnx-models.md) を参照してください。

```bash
cargo build --release -p tools --bin yardstick_label
mkdir -p runs
export ORT_DYLIB_PATH=/path/to/onnxruntime-linux-x64-gpu-1.24.x/lib/libonnxruntime.so
export LD_LIBRARY_PATH=/path/to/onnxruntime/lib:/path/to/cuda/lib64${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
target/release/yardstick_label \
  --in "$SHOGI_DATA/teachers/floodgate_2025_val_r3000.hcpe" --out runs/dlsuisho_floodgate.jsonl \
  --onnx-model /path/to/DL_suisho.onnx --onnx-gpu-id 0 --onnx-batch-size 1024 --onnx-eval-scale 600 \
  --source floodgate
```

GPU のバッチ推論で、CPU の NNUE 探索に数十分かかる処理が数分で終わることがあります。TensorRT 使用時の終了処理で起こることがある `corrupted double-linked list`（終了コード 134）を避けるため、ONNX モードは正常時に出力をすべて書き終えてから即時終了します。

## 出力の読み方

1 行が 1 局面です。HCPE の評価値は PSV の `score` と同じ手番基準の形式のまま保存し、採点でも同じ規約を使います。

| フィールド | 型 | 説明 |
|---|---|---|
| `stm` | char | 手番（`b`/`w`） |
| `wdl` | float | 実対局結果（手番側の勝ち 1.0 / 負け 0.0 / 引き分け 0.5） |
| `eval_ref` | int | 検証用 HCPE の保存教師値（cp） |
| `eval_label` | int | 探索値または ONNX の静的評価（cp） |
| `eval_band` | string | `eval_ref` の \|cp\| 帯（`0-150`/`151-600`/`601-1500`/`1501+`/`mate`）。モデルが違っても分類をそろえるため `eval_ref` で決める |
| `nyugyoku` | string | 入玉の分類（`none`/`black_entered`/`white_entered`/`both_entered`） |
| `in_check` | bool | 王手局面か |
| `mate_ref` | bool | `eval_ref` が飽和域（\|cp\| >= 30000）か |
| `mate_label` | bool | NNUE 探索で詰みスコアが返ったか。ONNX では常に `false` |
| `source` | string | `--source` 指定時のみ |

HCPE の `gameResult`（0 は引き分け、1 は先手勝ち、2 は後手勝ち）を `wdl` に変換します。他の値や復号できない局面は飛ばして標準エラー出力に件数を出します。中断時は入力順に書けた分を残し、非ゼロで終了します。

## 決定性とメモリ

NNUE は局面ごとに独立に 1 スレッドで探索します。処理中と並べ替え待ちの件数を制限して入力順に書くため、ピークメモリは入力件数に比例せず、同じ入力なら `--threads 1` と `--threads 0` の出力がビット単位で一致します。

ONNX もバッチごとに入力順に書きます。CUDA EP（FP32）は **同一 ORT/driver/model なら実行間で
bit 一致**しますが、ORT/driver/cuBLAS のバージョンが変わると微小に変わりえます。TensorRT EP（FP16, `--onnx-tensorrt`）
は **bit 一致を保証しません**（FP32 とも微小に異なる）。モデル間を比較する時は **推論方式/ORT/driver/model を固定**
してください。なお NNUE 探索モードの「`--threads` 非依存に bit 一致」は ONNX モードには当てはまりません（別経路）。

## 出力先の保護

NNUE モードでは、入力 HCPE と指定した NNUE・進行度係数・SPSA パラメータへの出力を拒否します。
ONNX モードでは、入力 HCPE と `--onnx-model` に指定したファイルを保護対象とし、無視される NNUE 用オプションのファイルは開きません。
ONNX モデルから参照される外部 tensor data、ORT のランタイムライブラリ、TensorRT cache 内のファイルは検査対象外です。
同一パス、symlink、hardlink、Windows の大小文字違いによる同一実体への出力を検査します。

`--capture-depths` の全出力は、資源との衝突と出力同士の衝突をまとめて検査してから上書きします。
後続の出力に衝突があっても、先行する既存出力を切り詰めません。衝突しない既存出力は上書きされます。
同時アクセスや途中失敗時の制約は[共通の出力保護](tools-reference.md#ラベル評価ツールの出力保護)を参照してください。
