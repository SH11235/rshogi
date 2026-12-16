# expand_psv_from_policy — 方策モデルで候補手の次局面を作る

PSV の各局面で ONNX モデルを使い、選択確率が指定した割合を超える手を指した局面を別の PSV に書き出します。合法手だけのロジットを softmax で正規化します。

## クイックスタート

```bash
cargo run --release -p tools --bin expand_psv_from_policy -- \
  -i source.psv -o children.psv \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/policy.onnx" --threshold 10
```

事前に `ORT_DYLIB_PATH` を ONNX Runtime の共有ライブラリのパスに設定してください（例は `export ORT_DYLIB_PATH=/path/to/libonnxruntime.so`）。既定では CUDA の GPU 0 を使います。CPU で動かすときは `--gpu-id=-1` を加えます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 展開元の PSV（1 件 40 バイト） |
| `-o`、`--output PATH` | 必須 | 次局面の PSV の保存先 |
| `--dlshogi-onnx-model PATH` | — | 基本 plane 形式か `stm-tokens-v1` のモデル。`--onnx-model` とどちらか一方が必須 |
| `--onnx-model PATH` | — | 拡張 plane 形式のモデル。`--dlshogi-onnx-model` と排他。`aobazero-onnx` が必要 |
| `--draw-ply N` | `0` | 引き分け手数。拡張 plane 形式で 1〜512 のときだけ手数特徴量を調整する。0 以下・513 以上では調整なし |
| `--batch-size N` | `1024` | 一度に推論する局面数（1 以上） |
| `--gpu-id N` | `0` | GPU の番号。負の値で CPU |
| `--tensorrt` | off | GPU で TensorRT（FP16）を使う。`stm-tokens-v1` とは併用不可 |
| `--tensorrt-cache DIR` | — | TensorRT 使用時のエンジンキャッシュの保存先（UTF-8） |
| `--threshold X` | `10.0` | 選択確率の閾値（%）。ちょうどこの値の手は除く |

## モデルを選ぶ

基本 plane 形式と `stm-tokens-v1` は既定の `dlshogi-onnx` で使えます。拡張 plane 形式（AobaZero）を使うときは次のようにビルドします。

```bash
cargo run --release -p tools --features aobazero-onnx --bin expand_psv_from_policy -- \
  -i source.psv -o children.psv --onnx-model /path/to/model.onnx
```

### stm-tokens-v1 モデル

CUDA と CPU に対応します。モデルに次の名前・型・形状とメタデータが必要です。

| 項目 | 値 |
|---|---|
| 入力 `tokens` | `int64 [batch, 96]` |
| 出力 `output_policy` | `float32 [batch, 2187]` |
| 出力 `output_value` | `float32 [batch, 1]` |
| `rshogi.input_format` | `stm-tokens-v1` |
| `rshogi.policy_format` | `direction-destination-2187-v1` |
| `rshogi.value_format` | `stm-expected-score-sigmoid-v1` |

バッチ軸は動的にしてください。`--batch-size 1` のときだけ固定長 1 も使えます。入力には `int64` のバッファを繰り返し使い、`float32` の特徴量用メモリは確保しません。`output_value` に sigmoid を重ねて掛けることはありません。

## 出力の読み方

入力順に次局面を並べます。たとえば `--threshold 10` なら、確率が 10% を超える手が 3 つあれば 3 件、該当手が無ければ 0 件です。`Processed` は推論バッチに入れた局面数、`Expanded` は出力局面数です。

- `score`、`move16`、`game_result` は 0 です。評価値が必要なら [rescore_psv](rescore_psv.md) を使います。
- `game_ply` は親の手数に 1 を加え、上限の 65535 で止めます。`padding` は親の探索木標本マーカー（ビット 1）だけを引き継ぎます。

## 出力パスの保護

入力 PSV、モデル本体、`ORT_DYLIB_PATH` のライブラリと同じ実体への出力を拒否します。ハードリンクや大文字・小文字の違いも調べ、出力先のシンボリックリンクは参照先にかかわらず拒否します。ONNX Runtime の初期化前にパスを検査します。出力ファイルを開いた後も実体を再確認してから、ファイルのサイズを 0 にします。同時アクセスを防ぐ機能はありません。

外部ファイルに分けた重み（ONNX external tensor）、実行時に追加で読み込む依存ライブラリ、TensorRT のキャッシュは検査の対象外です。これらと別の出力先を選んでください。

## うまくいかないとき

- 入力サイズが 40 バイトの倍数でないと処理できません。
- plane 形式では、PSV の解析や PackedSfen の復号に失敗した行は `Errors` だけに数えます。バッチに入れた後で局面の復元に失敗した行は出力を飛ばし、`Processed` と `Errors` の両方に数えます。そのため、両者の合計が入力件数を上回ることがあります。
- `stm-tokens-v1` では不正な入力局面、未知の入力形式や矛盾するメタデータ、出力形状の違いで停止します。方策に非有限値がある場合や、価値が 0〜1 の有限値でない場合も、そのバッチの書き込み前に停止します。
- 入力は `--batch-size` ごとに処理し、出力先には処理開始時から直接書き込みます。失敗や中断で途中までの結果が残ることがあります。上書き前の内容には戻せません。

## 関連資料

[教師データの加工例](pack_tools.md#expand_psv_from_policy)・[ONNX モデルの入力](onnx-models.md)
