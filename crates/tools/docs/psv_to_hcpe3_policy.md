# psv_to_hcpe3_policy — PSV に ONNX の方策を付けて HCPE3 に変換する

PSV の各行を、ONNX モデルの方策候補を持つ 1 手の HCPE3 対局に変換します。局面・勝敗・評価値は PSV から取ります。学習中に同じ設定で方策を付け、必要に応じて保存するには [psv_to_dl_rows](psv_to_dl_rows.md) を使います。

## クイックスタート

```bash
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
cargo build --release -p tools --bin psv_to_hcpe3_policy --bin hcpe3_to_dl_rows
./target/release/psv_to_hcpe3_policy \
  --input "$SHOGI_DATA/teachers/train.psv" \
  --output "$SHOGI_DATA/teachers/train-policy.hcpe3" \
  --model "$SHOGI_DATA/nnue/default.onnx"
```

ONNX Runtime の共有ライブラリを指定します。既定では GPU 0 を使います。`.hcpe3` と付随する `.hcpe3.json` の両方が未作成の名前を選んでください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | 入力 PSV（1 行 40 バイト） |
| `--output PATH` | 必須 | 出力ファイル（拡張子は `.hcpe3`） |
| `--score-label TYPE` | `single` | `single` / `dual-base` / `dual-dl` / `dual-gated` から選ぶ |
| `--moves-psv PATH` | — | 実着手を補う別の通常 PSV。dual-label のときだけ指定できる |
| `--start-row N` | `0` | 読み始める行番号（0 始まり、末尾まで） |
| `--rows N` | — | 読む行数の上限。省略時や指定件数に満たない場合は末尾まで |
| `--model PATH` | 必須 | 条件に一致しない行に使う ONNX モデル。dlshogi の平面入力と rshogi Transformer のトークン入力に対応 |
| `--route CONDITION=MODEL` | — | `--model` が必要。`padding:N`（0〜255）または `entered:none` / `entered:one` / `entered:both` を指定。繰り返すと最初に一致したモデルを使う |
| `--top-k N` | `16` | 保存する合法手の上限（1〜593）。`--model` が必要 |
| `--temperature X` | `1` | 方策の softmax 温度（正の有限値）。`--model` が必要 |
| `--batch-size N` | `256` | モデルごとの推論バッチの上限（1 以上）。`--model` が必要 |
| `--read-rows N` | — | 振り分け前に読む行数（1 以上、省略時はバッチ幅の 4 倍）。`--model` が必要 |
| `--gpu-id N` | `0` | 負値は CPU、0 以上は CUDA デバイス番号。`--model` が必要 |
| `--cuda-arena-mib N` | — | モデルごとの CUDA アリーナ上限（1 MiB 以上、バイト数が `usize` に収まる範囲）。`--model` と GPU が必要 |
| `--tensorrt` | off | TensorRT を使う。`--model` と GPU が必要 |
| `--tensorrt-cache DIR` | — | エンジンの保存先。`--tensorrt` が必要 |
| `--tensorrt-workspace-mib N` | — | ビルダーのワークスペース上限（1 MiB 以上、バイト数が `usize` に収まる範囲）。`--tensorrt` が必要 |

## 局面ごとにモデルを選ぶ

`--route padding:1=model.onnx` は PSV の byte 39 が 1 の行に一致します。
`--route entered:one=model.onnx` は片方の玉だけが敵陣三段にいる行に一致します。`entered:none` はどちらも入っていない行、`entered:both` は両方が入っている行に一致します。
利き・局面全体の特徴を足したトークン入力 (`stm-tokens-v2-*`) のモデルでは、局面全体の特徴を 512 手で引き分け・27 点法の既定の規則と PSV の手数から作ります。
異なるルートで同じモデルパスを指定しても一度だけ読み込みます。読み込んだ行をモデル別に推論し、元の行順で出力します。

メモリ上限を省くと各プロバイダーの既定値を使います。キャッシュはモデルやワークスペース上限などの推論設定ごとに分かれます。

## 着手と評価値を選ぶ

通常 PSV の `move16` が非ゼロなら候補の順位にかかわらず、その着手を記録します。着手が無い場合は方策候補の 1 位を記録します。
候補手の確率を最大確率に対する比で表し、最大の訪問数を 65,535 に合わせます。訪問数は四捨五入し、各候補に最低 1 を割り当てます。同じロジットの候補は HCPE3 の着手コード順です。

dual-label PSV では方策候補の 1 位を着手として記録します。元の着手を残す場合は、同じ全行数・行順の通常 PSV を `--moves-psv` に渡します。選択範囲の局面・手数・勝敗が一致することを検査し、その通常 PSV の `move16` がゼロなら方策候補の 1 位を使います。
`dual-base` は base、`dual-dl` は DL、`dual-gated` は byte 39 が 1 なら base、0 なら DL を使います。評価値の指定は [psv_to_dl_rows](psv_to_dl_rows.md) と共通です。

## 出力の読み方

標準エラー出力に約 5 秒ごとと処理の最後に、処理行数と毎秒の局面数を表示します。

完了時に `.hcpe3` と `.hcpe3.json` を公開します。
公開中の強制終了で JSON だけが残った場合は、実行が終わっていることを確認してから、その JSON を取り除くと同じ名前を使えます。
JSON には使用を指定したモデルのパスと SHA-256、ルートと出力行数、元 PSV のパスとサイズ、開始行と出力行数 (`rows`)、方策・評価値の設定が入ります。`move_sources` に着手の取得元ごとの件数を記録します。`psv` は入力 PSV、`moves_psv` は `--moves-psv`、`policy_top1` は方策候補の 1 位です。
着手の指定が無く合法手も無い局面を飛ばし、`skipped_no_legal_moves` と標準エラー出力の集計に件数を記録します。通常 PSV は先頭の最大 10 万行で着手コードの形式を検査します。局面を展開できない行や、指定された着手が非合法の行があると、0 始まりの入力行番号を出して終了します。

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
      "size": "<archive の実サイズ（バイト数）に数値で置換>"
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
