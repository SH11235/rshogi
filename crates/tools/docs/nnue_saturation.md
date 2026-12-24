# nnue_saturation — 局面ごとの活性の飽和を層別に集計

LayerStacks と LayerStacks-DenseConcat の実局面で、活性が量子化の上限に達した割合を bucket ごとに調べます。割合が高いほど上限で情報が失われています。

## クイックスタート

```bash
cargo run -p tools --release --bin nnue_saturation -- \
  --nnue "$SHOGI_DATA/nnue/model.bin" \
  --progress-coeff "$SHOGI_DATA/progress/progress.bin" \
  --progress-buckets 8 \
  --sfens sfens.txt \
  --out saturation.json
```

上の例はヘッダに `ls_bucket=` が無いモデル用です。指定があるモデルでは `--nnue` と `--sfens` だけで推論と同じ振り分けを使います。`--bucket-mode`、`--progress-buckets`、`--progress-coeff` は競合するため省いてください。最大 64 bucket（PSQT 付きは最大 32）、`ls_bucket=` は最大 3 軸に対応します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | 必須 | 集計するモデル |
| `--sfens PATH` | 必須 | 1 行に 1 局面を書いた SFEN ファイル |
| `--bucket-mode MODE` | — | ヘッダに指定が無いときは `progresskpabs`（省略時）か `progresskpabsq16` |
| `--progress-buckets N` | — | ヘッダに指定が無いときは必須。学習時の bucket 数（1 以上、格納数以下） |
| `--progress-coeff PATH` | — | 進行度の係数（f64、リトルエンディアン）。進行度方式で 2 bucket 以上なら必須 |
| `--count N` | — | 先頭から読む行数。空行も数えるが集計しない。省くと全行 |
| `--out PATH` | — | 標準出力と同じ JSON をファイルにも書く。既存ファイルは上書きする |

## モデルに合わせてビルドする

FT の幅と種類をモデルに合わせます。Threat 付きなら `--features nnue-threat` と同じ Threat profile の feature を使い、PSQT も使うなら `nnue-psqt` を加えます。

- L2=64 の SplitSkip モデルでは寸法に合わせて `--features layerstacks-1024x15x64`、`--features layerstacks-1536x15x64`、`--features layerstacks-2304x15x64`、`--features layerstacks-3072x15x64` のいずれかをビルド時に指定します。
- DenseConcat では `--no-default-features` を付け、FT の種類・FT 幅・Threat 幅・ThreatProfile の IDに合う [DenseConcat 専用 edition](eval_sfens.md#layerstacks-denseconcat) を `--features` で指定します。

静的な LayerStacks 専用の読み込み処理を使うので、ほかのクレートから universal edition の `nnue-runtime-dimensions` が同じビルドに加わっていても静的な構造を保てます。 `--progress-buckets 1` では常に bucket 0 を選びます。進行度係数の再読み込みと、bucket 数や係数の指定が合わない場合の扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

## 出力の読み方

JSON の `positions` は集計した局面数、`total` は全体、`per_bucket` は 1 局面以上入った bucket 別の集計です。ヘッダを使うと `bucket_mode` は `"spec"`、`progress_coeff` は `null` になり、`progress_buckets` は省略されます。

各段の `*_sat` は上限への到達数、`*_total` は総数、`*_rate` はその比（総数 0 なら 0）です。**FT の上限はヘッダの QA（既定 127、255 の場合もあります）**、後段の活性は u8 の 0〜127 に収めるので上限は 127 です。

| 段 | 内容 |
|---|---|
| `ft` | pairing 前の FT 因子（駒と Threat の accumulator の和）の QA 到達率。両視点の合計で `2 × FT 幅` 要素 |
| `l1_act` | SplitSkip は skip 出力を除いた fc_0 の SqrClippedReLU と ClippedReLU（各 `fc_0 の出力幅 − 1` 要素）。DenseConcat は fc_0 の全出力に両方を適用（各 `fc_0 の出力幅` 要素） |
| `l2_act` | SplitSkip は fc_1 の ClippedReLU（`L2` 要素）。DenseConcat は fc_1 の SqrClippedReLU と ClippedReLU（各 `L2` 要素） |

1 局面あたりの `l1_act_total` / `l2_act_total` は LayerStacks 2304-15-64（SplitSkip）が 30 / 64、
LayerStacks-DenseConcat 1536-16-64 と 2304-16-64 はともに 32 / 128 です。

Threat が有効なら推論と同じく駒と Threat の累積値を i16 で加え、あふれた分を折り返します。この和を `ft` の計数と `l1_act`・`l2_act` の入力に使います。Threat が無ければ駒だけを使います。PSQT は別に評価値へ加算するので含めません。

## 飽和する局面を絞り込む

評価値の大きい入玉局面と一般局面で `--sfens` を替え、どの bucket で飽和率が上がるかを比べます。重み自体の飽和（i8 の全結合層の重みが ±127 に張り付く割合や FT の i16 の飽和への近さ）は rshogi-nnue（tatara）の `crates/nnue-format/examples/clamp_stats.rs` で調べます。

Threat 付きモデルで駒だけを計測した結果は、JSON の項目名が同じでも合成後の値と直接比べられません。保存済みの結果を一律に無効にしたり置き換えたりせず、バイナリのコミット、ビルド時の feature、モデル、局面集合を確認して同条件で測り直してください。
