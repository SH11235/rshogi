# dl_accuracy

実着手と手番側の勝敗を持つ 40 バイト PSV を入力順に読み、ONNX モデルの一致数と一致率を JSON で出力します。dlshogi の基本 plane 入力と rshogi の token 入力に対応します。元データが HCPE の場合は [hcpe_to_psv](hcpe_to_psv.md) で変換し、変換時の除外行数も確認してください。勝敗の flag bit が立った行を変換時に除くと、元の HCPE を読む dlshogi の `test.py` と batch の区切りがずれ、作者互換の `author` の値が一致しないことがあります。

```bash
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
cargo run --release -p tools --bin dl_accuracy -- \
  --model model.onnx --input floodgate.psv --batch-size 1024
```

`--model` と `--input` は必須です。`--batch-size` は既定 1024、`--device` は既定 -1（CPU）です。CUDA はデバイス番号で指定します。CPU・CUDA のどちらでも、`ORT_DYLIB_PATH` に使用する ONNX Runtime の共有ライブラリのファイルパスを設定してください。

| JSON 欄 | 集計方法 |
|---|---|
| `author` | dlshogi の `test.py` と同じく、先頭から完全な batch に収まる行を採点 |
| `all` | 最後の部分 batch も含め、1 行につき 1 票 |
| `discarded_rows` | `author` で除外した末尾の行数 |
| `training_overlap_rows` | `--training-psv FILE` と 盤面・持駒・手番が一致する検証行数。未指定は null |

両集計に分母 `rows`、方策の全 2187 ラベルでの一致率 `policy`、合法手に限った一致率 `legal_policy`、価値の二値一致率 `value`、それぞれの一致数（`_correct`）を出します。率は 0〜1 で、分母が 0 のときは null です。方策の同点は最小のラベルを選びます。価値は予測値が 0.5 以上なら正、教師は勝ち・引き分けを正、負けを負とします。非合法な実着手や不正な勝敗、途中で切れたレコードはエラーになります。

例えば、856,923 行を幅 1,024 で読むと、`author.rows` は 856,064、`all.rows` は 856,923、`discarded_rows` は 859 です。

`--training-psv` による重複の照合は検証集合を最大 100 万行ずつに分け、各区間の全局面が見つかるかファイル末尾に達するまで学習用 PSV を先頭から読みます。学習側の読み取り行数の上限は「検証行数を 100 万で割って切り上げた値 × 学習行数」です。検証側の同一局面は行ごとに数え、学習側の繰り返しは一致数に加算しません。
