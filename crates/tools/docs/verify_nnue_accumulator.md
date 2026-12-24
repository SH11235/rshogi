# verify_nnue_accumulator — 差分更新と再計算の評価値を照合

平手初期局面から 1 手ずつ進め、LayerStacks の累積値（accumulator）を差分更新したときと再計算したときの評価値が完全に一致するかを調べます。

## クイックスタート

```bash
cargo run --release -p tools --bin verify_nnue_accumulator -- \
  --nnue-file "$SHOGI_DATA/nnue/spec-model.bin" --moves 50
```

ヘッダに `ls_bucket=` があれば上の例のように振り分けの引数をすべて省きます。指定すると競合エラーになります。ヘッダに無ければ `--ls-bucket-mode` が要ります。最大 64 bucket（PSQT 付きは最大 32）、`ls_bucket=` は最大 3 軸に対応します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue-file PATH` | 必須 | 検証する LayerStacks モデル |
| `--moves N` | `50` | 試行回数の上限。合法手がない回も数える。0 では照合しない |
| `--ls-bucket-mode MODE` | — | ヘッダに指定が無い LayerStacks で必須。`progresskpabs`、`progresskpabsq16`、`kingrank9`（格納数 9、進行度の引数と併用不可） |
| `--ls-progress-buckets N` | — | 進行度方式で必須。学習時の bucket 数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度の係数。2 bucket 以上の進行度方式で必須。リトルエンディアンの f64 形式。`progresskpabs` では f32 も可 |

## ヘッダに振り分けの指定が無いとき

学習時に進行度を 8 個に分けた例です。`progresskpabsq16` で係数を指定する場合は f64 形式の `progress.bin` を使います。進行度の bucket 数が 1 なら係数を省略できます。

```bash
cargo run --release -p tools --bin verify_nnue_accumulator -- \
  --nnue-file "$SHOGI_DATA/nnue/model.bin" \
  --ls-bucket-mode progresskpabs --ls-progress-buckets 8 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress.bin"
```

進行度係数の再読み込みと、bucket 数や係数の指定が合わない場合の扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

## モデルに合わせてビルドする

PSQT と Threat はそれぞれ単独でも併用でも、両方が無くても検証できます。L2=64 の SplitSkip モデルでは寸法に合わせて `--features layerstacks-1024x15x64`、`--features layerstacks-1536x15x64`、`--features layerstacks-2304x15x64`、`--features layerstacks-3072x15x64` のいずれかをビルド時に指定します。

LayerStacks-DenseConcat では `--no-default-features` と、FT の種類・FT 幅・Threat 幅・ThreatProfile の IDに合う [DenseConcat 専用 edition](eval_sfens.md#layerstacks-denseconcat) を指定します。静的な LayerStacks 専用の読み込み処理を使うので、ほかのクレートから universal edition の `nnue-runtime-dimensions` が同じビルドに加わっていても静的な構造を保てます。

## 出力の読み方

生成した合法手の先頭を指し、毎回、着手前に再計算した累積値から 1 手分を更新します。合法手が無ければその回は照合せず初期局面に戻ります。

- `Total`、`Pass`、`Fail` は実際の照合数、一致数、不一致数です。`ALL PASSED` でも `Total` が 0 なら検証できていません。
- 評価値が違うと標準エラー出力に `MISMATCH` と 0 始まりの試行番号 `step`、指し手、`refresh` と `update` の値が出ます。合法手がなく照合を飛ばした回も `step` は進みます。
- 不一致時に駒の累積値に差があれば、視点別に異なる要素数も出ます。Threat の差分要素数も表示するには、`tools` のビルド時に `--features nnue-threat` を指定します。累積値の全要素の一致は合否の条件には含めません。
- 10 件の不一致で検証を打ち切ります。1 件でも不一致があればエラーで終わります。
