# ONNX モデル — 入力形式と推論環境の選び方

定跡や教師データの処理で方策（policy）と局面の期待得点（value）を求めるときに使うモデルの条件をまとめます。各ツールはモデルのメタデータから基本 plane 形式と token 形式を判別します。

## クイックスタート

```bash
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
cargo run --release -p tools --bin label_bench_dl -- \
  --in label_bench.jsonl --out label_bench.dl.jsonl \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/model.onnx" \
  --onnx-gpu-id=-1 --onnx-batch-size 1
```

上の例は `sfen` を持つ JSONL に CPU で評価値を付けます。出力先は上書きします。`dlshogi-onnx` は既定で有効です。ONNX Runtime の共有ライブラリを `ORT_DYLIB_PATH` に指定し、次の表からツールに合うオプションを選んでください。

## ツールごとの指定

| ツール | モデル指定 | 最大バッチサイズ（1 以上、既定 1024） | cp 変換スケール（正の有限値、既定 600） |
|---|---|---|---|
| [book_rescore](book_rescore.md) | `--dlshogi-onnx-model` | `--onnx-batch-size` | `--eval-scale` |
| [yardstick_label](yardstick_label.md) | `--onnx-model` | `--onnx-batch-size` | `--onnx-eval-scale` |
| [label_bench_dl](label_bench_dl.md) | `--dlshogi-onnx-model` | `--onnx-batch-size` | `--onnx-eval-scale` |
| [policy_rollout_psv](policy_rollout_psv.md) | `--dlshogi-onnx-model` | `--parallel` | `--onnx-eval-scale` |

- `book_rescore` では `--dlshogi-onnx-model` と `--engine` のどちらか一方だけを必ず指定します。
- `yardstick_label` では `--onnx-model` と `--capture-depths` を併用できません。

### 4 ツール共通の推論オプション

| オプション | 既定値 | 使い方 |
|---|---|---|
| `--onnx-gpu-id` | `0` | CPU では `--onnx-gpu-id=-1`、CUDA では非負の GPU ID を指定します。 |
| `--onnx-tensorrt` | 無効 | 基本 plane 形式で GPU を使う場合に TensorRT を有効にします。CPU や token 形式とは併用できません。 |
| `--onnx-tensorrt-cache` | 未指定 | TensorRT エンジンのキャッシュ保存先を指定します。`--onnx-tensorrt` が有効な場合だけ使います。 |

## 入力形式の見分け方

B は一度に処理する局面数です。最大バッチサイズが 1 を超える場合、モデルのバッチ軸は可変にしてください。末尾の少数の局面も処理し、入力順に結果を返します。

| 形式 | 入力 | 内容 |
|---|---|---|
| 基本 plane（float） | `input1:[B,62,9,9]` と `input2:[B,57,9,9]` | dlshogi 配布モデルと互換 |
| 基本 plane（u8） | `input1_u8:[B,62,9,9]` と `input2_u8:[B,57,1,1]` | 第 2 入力は各 plane に 1 つの値 |
| 基本 plane（ビット圧縮 u8） | `input1_packed:[B,628]` と `input2_packed:[B,8]` | 1 局面あたり 628 バイトと 8 バイト |
| `stm-tokens-v1` | int64 の `tokens:[B,96]` | 盤上の 81 マス、持駒 14 種、元の先後 |
| `stm-tokens-v2-attacks` | u8 の `tokens:[B,2769]` | 基本の 96 列と利き・当たり |
| `stm-tokens-v2-position` | u8 の `tokens:[B,102]` | 基本の 96 列と局面全体の特徴 |
| `stm-tokens-v2-attacks-position` | u8 の `tokens:[B,2775]` | 基本の 96 列、局面全体の特徴、利き・当たりの順 |

token 形式の列の並びは [rshogi-dl-usi の README](../../rshogi-dl-usi/README.md) を参照してください。すべての token 形式で次のメタデータが必要です。基本 plane 形式はこれらが無いモデルも読み込めます。テンソルの名前・型・形状がメタデータと合わないと読み込み時にエラーになります。

| key | token 形式の値 |
|---|---|
| `rshogi.input_format` | 上表の該当する token 形式名 |
| `rshogi.policy_format` | `direction-destination-2187-v1` |
| `rshogi.value_format` | `stm-expected-score-sigmoid-v1` |

## 局面全体の特徴を使うとき

次のツールでは、入玉宣言に要る点数と引き分けまでの手数を **27 点法（`CSARule27`）・512 手で引き分け** の規則で作ります。この設定は変えられません。教師の対局規則が異なると、学習時と特徴がずれます。

- 上の表の 4 ツール（共通の `onnx_value` を使用）
- [rescore_psv](rescore_psv.md)・[psv_to_hcpe3_policy](psv_to_hcpe3_policy.md)・`psv_to_dl_rows` の方策付け（手数は PSV の `game_ply`）
- [nnue_mcts_gensfen](nnue_mcts_gensfen.md)・[dl_accuracy](dl_accuracy.md)・[relabel_hcpe3](relabel_hcpe3.md)

## 出力の読み方

- `output_policy:[B,2187]` は手番に合わせて正規化した方向と移動先のロジットです。ツールが合法手を選びます。
- `output_value:[B,1]` はシグモイド適用済みの手番側の期待得点 p（0〜1）です。value だけを使う場合も両方の出力があるモデルを読みますが、呼び出し側へ policy をコピーしません。

cp に換算するときは p を `[0.001,0.999]` に収め、`scale * ln(p/(1-p))` の小数部を切り捨てます。既定の尺度は 600 です。`label_bench_dl` は後手番の出力の符号を反転し、ほかのツールは各ツールの手番に関する規約に従います。PSV の値の切り詰めや `game_result`、HCPE 変換時の `evalfix` は各ツールの設定に従います。
