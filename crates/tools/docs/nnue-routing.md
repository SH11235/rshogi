# LayerStacks — モデルに合わせた bucket の振り分け

LayerStacks は局面に応じて、モデルに格納した複数の後段（bucket）から 1 つを選びます。最大 64 bucket、PSQT 付きは最大 32 bucket で、ヘッダの `ls_bucket=` には最大 3 軸を指定できます。

## クイックスタート

まずモデルのヘッダに `ls_bucket=` があるか確認します。次は [eval_sfens](eval_sfens.md) で局面ごとの `bucket` を見る例です。

```bash
# ヘッダに振り分けの指定があるモデル
cargo run --release -p tools --bin eval_sfens -- \
  --nnue "$SHOGI_DATA/nnue/spec-model.bin" --sfens sfens.txt

# 指定が無く、学習時に progresskpabs で 8 bucket を使ったモデル
cargo run --release -p tools --bin eval_sfens -- \
  --nnue "$SHOGI_DATA/nnue/model.bin" --sfens sfens.txt \
  --bucket-mode progresskpabs --progress-buckets 8 \
  --progress-coeff "$SHOGI_DATA/progress/progress.bin"
```

**ヘッダに指定があれば、方式・進行度の bucket 数・係数はすべて省いてください。** 指定が無いときは学習時の方式と数に合わせます。

## ヘッダに `ls_bucket=` があるとき

次のツールは USI と同じ規則で自動選択します。`progresskpabs` の明示も含め、振り分けを重ねて指定すると競合エラーになります。

- `preprocess_psv`、`rescore_psv`、`gensfen` の native バックエンド、`benchmark` の内部 API
- `label_bench_positions`、`rescore_hcpe`、`yardstick_label`、`verify_nnue_accumulator`、`ek_testset`、`nyugyoku_metrics`
- `nnue_saturation`、`bench_nnue_eval`

`eval_sfens` も自動選択します。互換性のため `--bucket-mode progresskpabs` を明示してもヘッダを使います。ほかの方式や進行度の bucket 数・係数を指定するとエラーになります。

## 起動時の設定条件

ヘッダに `ls_bucket=` が無い LayerStacks モデルでは、次のように指定します。

| 方式 | モデルの格納数 | 振り分けに使う bucket 数 | 進行度係数 |
|---|---|---|---|
| `progresskpabs` | モデルによる | 1 以上、格納数以下で明示 | 1 なら省略可、2 以上は必須 |
| `progresskpabsq16` | モデルによる | 1 以上、格納数以下で明示 | 1 なら省略可、2 以上は必須（f64 形式） |
| `kingrank9` | 9 | 指定しない | 指定しない |

振り分けに 1 つしか使わない場合も、指定した係数ファイルは読み込んで形式を検証します。LayerStacks 以外のモデルに振り分けを指定するとエラーになります。

オプション名は各ツールの説明を参照してください。`eval_sfens` と `nnue_saturation` は `--bucket-mode` で `progresskpabs`（既定）か `progresskpabsq16` を選べます。`eval_sfens` では玉の段で選ぶ `kingrank9` も使えます。`ek_testset` と `nyugyoku_metrics` も `--bucket-mode` を使います。`ek_testset` で進行度のオプションだけを指定すると `progresskpabs` になります。

## 進行度係数の選び方

USI の `LS_PROGRESS_COEFF` と同じリトルエンディアンの f64 形式の `progress.bin` を使います。同じファイルから `progresskpabs` 用の f32 係数（tatara と同じ方式）と `progresskpabsq16` 用の整数係数（`round(w * 65536)`）を作ります。量子化の境界で異なる bucket を選ぶことがあるので、学習時の方式に合わせてください。`verify_nnue_accumulator` が受け付ける f32 形式のファイルは `progresskpabsq16` には使えません。

## 係数を替えるとき

読み込んだ係数はメモリに保持します。実行中にファイルを差し替えても読み直さないので、使う係数のパスを指定してツールを再起動してください。同じパスのファイルを差し替えた場合も再起動が必要です。native 探索ではスタックの生成・リセット時、`gensfen` の bucket 集計では各ワーカーの開始時に取得した値を使います。`rescore_psv` の係数の SHA は評価に使う読み込み済みのバイト列から求めます。

## うまくいかないとき

### 格納数と振り分けに使う数が違う

たとえば格納数が 9 でも学習時に 8 個を使ったなら、8 を指定して bucket 0〜7 を使います。格納数より少ないと `rescore_psv`、`preprocess_psv`、`gensfen`（native）は両方の数を標準エラー出力に 1 行で表示します。`--validate-only` では `warnings` に `routing_buckets_mismatch` として返します。`rescore_psv` の互換オプション `--allow-routing-buckets-mismatch` を付けても格納数は超えられません。

### 設定や係数の読み込みでエラーになる

方式・bucket 数・係数の要否を検証し、係数を読み込んでから設定を適用します。失敗したときはそれまでの振り分けと係数を維持します。モデルの読み込みや `FV_SCALE` の設定まで元に戻る保証はありません。
