# psv_to_hcpe3_policy

PSV の各行を、ONNX モデルの方策候補を持つ 1 手の HCPE3 対局へ変換します。
局面・実着手・勝敗・評価値は PSV から取ります。実着手として保存したい手が `move16` に入っている PSV を指定してください。候補手は合法手の方策 softmax の上位から取り、実着手が上位に入らない場合もそのまま記録します。
候補手の確率を最大確率に対する比で表し、最大の訪問数を 65,535 に合わせます。訪問数は四捨五入し、各候補に最低 1 を割り当てます。同じロジットの候補は HCPE3 の着手コード順です。

## 実行例

```bash
cargo build --release -p tools --bin psv_to_hcpe3_policy --bin hcpe3_to_dl_rows
./target/release/psv_to_hcpe3_policy \
  --input "$SHOGI_DATA/teachers/train.psv" \
  --output "$SHOGI_DATA/teachers/train-policy.hcpe3" \
  --model "$SHOGI_DATA/nnue/default.onnx"
```

| オプション | 意味 |
| --- | --- |
| `--model` | 既定の ONNX モデル。dlshogi の平面入力と rshogi Transformer のトークン入力に対応 |
| `--route CONDITION=MODEL` | 繰り返し指定可。最初に一致した条件のモデルを使用し、一致しなければ既定モデルを使用 |
| `--top-k` | 保存する合法手の上限。1〜593、既定 16 |
| `--temperature` | 方策 softmax の温度。正の有限値、既定 1 |
| `--batch-size` | 一度に読む行数とモデルごとの推論バッチの上限。既定 256 |
| `--gpu-id` | CUDA デバイス番号。既定 0、負値は CPU |
| `--tensorrt` / `--tensorrt-cache` | TensorRT を使う場合に指定。キャッシュの保存先は任意。指定時はモデルと推論設定ごとに分ける |
| `--start-row` / `--rows` | 0 始まりの開始行と最大行数。行数の省略時は末尾まで。指定件数より手前に末尾があれば末尾まで |
| `--score-label` | `single` (既定)、`dual-base`、`dual-dl`、`dual-gated` |
| `--moves-psv` | dual-label の実着手を供給する通常 PSV |

`--route padding:1=model.onnx` は PSV の byte 39 が 1 の行に一致します。
`--route entered:one=model.onnx` は片方の玉だけが敵陣三段にいる行に一致します。`entered:none` と `entered:both` も指定できます。
異なるルートで同じモデルパスを指定しても一度だけ読み込みます。読み込んだ行をモデル別に推論し、元の行順で出力します。

dual-label PSV の実着手欄には DL 評価値が入るため、同じ全行数・行順の通常 PSV を `--moves-psv` に渡します。
選択範囲の局面・手数・勝敗が一致することを検査し、通常 PSV の `move16` を使います。元の実着手を残す場合は、`rescore_psv --emit-bestmove` などで着手を書き換える前の PSV を使ってください。`dual-base` は base、`dual-dl` は DL、`dual-gated` は byte 39 が 1 なら base、0 なら DL を使います。評価値の指定は [psv_to_dl_rows](psv_to_dl_rows.md) と共通です。

完了時に `.hcpe3` と `.hcpe3.json` を公開します。既存ファイルがある場合は別の出力先を指定してください。
公開中の強制終了で JSON だけが残った場合は、実行が終わっていることを確認してから、その JSON を取り除くと同じ名前を使えます。
JSON には使用を指定したモデルのパスと SHA-256、ルートと該当行数、元 PSV のパスとサイズ、出力範囲と行数、方策・評価値の設定が入ります。進捗と処理速度は標準エラー出力に表示します。局面を展開できない行や実着手が非合法の行があると、0 始まりの入力行番号を出して終了します。

## DL 学習用マニフェスト

学習ストリームは非圧縮の `.hcpe3` をそのまま読みます。既存の `.hcpe3.xz` 対応も利用できます。
次の内容を `$SHOGI_DATA` 配下の JSON に保存し、パス、SHA-256、サイズを実ファイルの値で置き換えてください。JSON のパスには展開済みの絶対パスを指定します。ここでのマニフェストは、変換時に出力されるメタデータ JSON とは別のファイルです。

```json
{
  "format": "rshogi-dl-hcpe3-stream-v1",
  "encoder": "/path/to/target/release/hcpe3_to_dl_rows",
  "encoder_sha256": "<encoder の SHA-256>",
  "archives": [
    {
      "path": "/path/to/shogi-data/teachers/train-policy.hcpe3",
      "sha256": "<archive の SHA-256>",
      "size": 106
    }
  ],
  "protected_tokens": null,
  "heldout_modulus": 0,
  "seed": 42,
  "policy_temperature": 1.0,
  "value_eval_weight": 1.0,
  "value_eval_scale": 0.0016666666666666668
}
```

`value_eval_weight: 1.0` は価値教師を PSV の評価値だけから計算する設定です。係数 600 の PSV には `value_eval_scale` を 1/600 に設定します。
`policy_temperature: 1.0` では HCPE3 に記録した候補手の訪問比をそのまま使います。
`protected_tokens: null` と `heldout_modulus: 0` は学習行の除外を行わない設定です。検証データと重複する局面を除外する場合は、`protected_tokens` にトークン列ファイルの `path` と `sha256` を設定してください。

現行の HCPE3 マニフェストは、登録した全アーカイブで価値教師の設定を共有します。PSV 由来と GCT の HCPE3 に別々の `value_eval_weight` を付け、指定比率で混ぜる機能はありません。
