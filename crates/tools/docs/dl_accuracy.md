# dl_accuracy — ONNX モデルの指し手と勝敗の一致率を測る

実着手と手番側の勝敗を記録した 40 バイトの PSV を入力順に読み、ONNX モデルの予測が当たった件数と割合を JSON で出します。[hcpe_to_psv](hcpe_to_psv.md) で HCPE から変換した場合は、除外した行数も確認してください。

## クイックスタート

```bash
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
cargo run --release -p tools --bin dl_accuracy -- \
  --model "$SHOGI_DATA/nnue/model.onnx" --input "$SHOGI_DATA/teachers/floodgate.psv" --batch-size 1024
```

CPU・CUDA のどちらでも、`ORT_DYLIB_PATH` に ONNX Runtime の共有ライブラリのファイルを指定してください。

`stm-tokens-v2-*` の局面全体の特徴には、512 手で引き分け・27 点法の規則を使います。
PSV の `game_ply` は復元せず、どの局面も 1 手目として引き分けまでの残り手数を計算します。[ONNX モデルの入力](onnx-models.md) も参照してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--model PATH` | 必須 | 基本 plane・`stm-tokens-v1`・`stm-tokens-v2-*` の ONNX モデル |
| `--input PATH` | 必須 | 検証用 PSV |
| `--batch-size N` | `1024` | 推論のバッチ幅（1 以上）。`author` の集計範囲も決まる |
| `--device N` | `-1` | 負値は CPU、0 以上は CUDA デバイス番号 |
| `--training-psv PATH` | — | 重複を照合する学習用 PSV |

## 一致率の読み方

| JSON 欄 | 集計方法 |
|---|---|
| `author` | 先頭から完全なバッチに収まる行を採点 |
| `all` | 最後の部分バッチも含め、1 行につき 1 票 |
| `discarded_rows` | `author` で除外した末尾の行数 |
| `training_overlap_rows` | `--training-psv FILE` と盤面・持駒・手番が一致する検証行数。未指定は null |

両集計に分母 `rows`、方策の全 2187 ラベルでの一致率 `policy`、合法手に限った一致率 `legal_policy`、価値の二値一致率 `value`、それぞれの一致数（`_correct`）を出します。率は 0〜1 で、分母が 0 のときは null です。方策の同点は最小のラベルを選びます。価値は予測値が 0.5 以上なら正、教師は勝ち・引き分けを正、負けを負とします。非合法な実着手や不正な勝敗、途中で切れたレコードはエラーになります。

例えば、856,923 行を幅 1,024 で読むと、`author.rows` は 856,064、`all.rows` は 856,923、`discarded_rows` は 859 です。

dlshogi の `test.py` と比べるときは、同じ行順とバッチ幅で `author` を見ます。勝敗のフラグビットが立った行を HCPE からの変換時に除くと、バッチの区切りがずれ、元の HCPE での結果と一致しないことがあります。

## 学習用 PSV との重複を調べる

`--training-psv` による重複の照合は検証集合を最大 100 万行ずつに分け、各区間の全局面が見つかるかファイル末尾に達するまで学習用 PSV を先頭から読みます。学習側の読み取り行数の上限は「検証行数を 100 万で割って切り上げた値 × 学習行数」です。検証側の同一局面は行ごとに数え、学習側の繰り返しは一致数に加算しません。
