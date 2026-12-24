# bench_nnue_eval — NNUE の推論時間を処理別に測る

NNUE の推論 1 回あたりの時間（ns/op）を測ります。棋力は測れません。探索の NPS を測るには [benchmark](benchmark.md) を使います。

## クイックスタート

```bash
cargo run -p tools --release --bin bench_nnue_eval -- \
  --nnue-file "$SHOGI_DATA/nnue/model.bin" --iterations 500000 --warmup 10000
```

- モデルの構造に合う feature でビルドします。最大 64 bucket（PSQT 付きは最大 32）、`ls_bucket=` は最大 3 軸に対応します。
- ヘッダに `ls_bucket=` があれば全モードでその指定を使います。`--ls-` で始まる 3 項目は指定すると競合します。LayerStacks 以外でもこの 3 項目は使えません。
- ヘッダに指定が無い LayerStacks では方式を明示します。進行度係数の再読み込みと、bucket 数や係数の指定が合わない場合の扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue-file PATH` | 必須 | 測るモデル |
| `--mode MODE` | `full` | 全体を測る `full` または下表の LayerStacks 専用モード |
| `--iterations N` | `500000` | 反復数。`full` では 1 以上が必須。専用モードでも 0 では測定値が無効になるため、1 以上を指定する |
| `--warmup N` | `10000` | 本計測前の反復数 |
| `--ls-bucket-mode MODE` | — | ヘッダに指定が無い LayerStacks で必須。`progresskpabs`、`progresskpabsq16`、`kingrank9`（格納数 9、進行度の引数と併用不可） |
| `--ls-progress-buckets N` | — | 進行度方式で必須。学習時の bucket 数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度の係数。2 bucket 以上の進行度方式で必須。f64 形式（リトルエンディアン）。指定すると bucket 選択の時間も測る |

## 進行度で振り分けるモデルを測る

ヘッダに振り分けの指定が無く、学習時に `progresskpabs` で 8 bucket を使った例です。

```bash
cargo run --release -p tools --bin bench_nnue_eval -- \
  --nnue-file "$SHOGI_DATA/nnue/model.bin" \
  --ls-bucket-mode progresskpabs --ls-progress-buckets 8 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress.bin"
```

## LayerStacks の一部だけを測る

各局面の入力と累積値（accumulator）を事前に用意します。`full` の初期局面固定の評価とは測定範囲が異なります。

| `--mode` | 測る処理 |
|---|---|
| `layer-stack-propagate` | 全結合層。L1 入力にはモデルの QA（127 または 255）と Threat の設定を反映する |
| `layer-stack-eval` | 局面ごとに準備した累積値からの評価 |
| `layer-stack-refresh-cache` | キャッシュを使った累積値の再計算 |
| `layer-stack-update-cache` | キャッシュを使った 1 手分の差分更新。玉以外の合法手がある局面を使う |

専用モードではモデルを読み直します。静的な LayerStacks 専用の読み込み処理を使うので、ほかのクレートから universal edition の `nnue-runtime-dimensions` が同じビルドに加わっていても静的な構造を保てます。L2 の中間出力も指定した幅で計算します。

- L2=64 の SplitSkip モデルでは寸法に合わせて `--features layerstacks-1024x15x64`、`--features layerstacks-1536x15x64`、`--features layerstacks-2304x15x64`、`--features layerstacks-3072x15x64` のいずれかをビルド時に指定します。
- DenseConcat では `--no-default-features` を付け、FT の種類・FT 幅・Threat 幅・ThreatProfile の IDに合う [DenseConcat 専用 edition](eval_sfens.md#layerstacks-denseconcat) を `--features` で指定します。

## 出力の読み方

画面表示に続けて JSON を出します。`--ls-progress-coeff` があると、本体の前に bucket の計測結果（`bucket_ns`、`bucket_ops_per_sec`、`num_buckets`）も別の JSON で出します。

### full

組み込みの 5 局面を使います。**評価だけを測るときは局面 0（初期局面）に固定します。**

| 項目 | 意味 |
|---|---|
| `refresh_ns` | 5 局面を巡回して累積値を再計算する時間 |
| `eval_ns` | 初期局面の準備済みの累積値から評価する時間。再計算、モデルの複製、メモリの割り当てを含まない |
| `total_ns` | 5 局面を巡回して毎回再計算と評価を行った時間。上の 2 項目の単純な和とは異なる |
| `evals_per_sec` | 再計算と評価を 1 秒に行える回数（`1e9 / total_ns`） |

`eval_ns` は独立した新しい評価器と値を照合し、固定局面でウォームアップしてから測ります。JSON の `eval_scope` は `"fixed-position"`、`eval_position_index` は 0、`eval_sfen` は対象局面です。

### LayerStacks 専用モード

`ns_per_op` と `ops_per_sec` に加え、事前に選んだ bucket の分布が `bucket_counts` に出ます。差分更新では着手後の分布です。JSON の `bucket_counts` は、件数が 1 件以上の bucket だけを `番号:件数` の形式で並べた文字列です。例えば `"0:2, 3:3"` は bucket 0 が 2 件、bucket 3 が 3 件を表します。すべて 0 件なら `"none"` です。

ヘッダで振り分けたときは `bucket_mode` が `"spec"` になります。`Architecture:` 行と JSON の `arch` はビルド構成によらず静的モデルの構造名（例 `LayerStacks-1536-16-32-CReLU`）です。

## 結果を比べるとき

バイナリのコミット、ビルド時の feature、CPU、モデル、振り分け、モード、反復数を記録してください。局面 0 の累積値のまま異なる局面を渡した計測と固定局面の `eval_ns` は同条件で比較できません。この違いだけで再計算込みの計測や探索 NPS の解釈まで変える必要はありません。
