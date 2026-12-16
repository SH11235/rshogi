# yardstick_score — 実際の勝敗と保存教師値によるラベルの採点

[yardstick_label](yardstick_label.md) が作った JSONL を読み、評価値を勝率に換算して、実際の勝敗や保存された教師の評価値と比べます。同じ検証局面に異なる探索深さ・設定・モデルでラベルを付けたファイルを並べて比較できます。

## クイックスタート

```bash
cargo build -p tools --bin yardstick_score --release
target/release/yardstick_score \
  runs/yardstick/threat1536_d9.jsonl \
  runs/yardstick/threat1536_d12.jsonl \
  runs/yardstick/threat1536_d15.jsonl \
  --out runs/yardstick/results.json
```

採点は数値計算だけなので、NNUE の推論用にモデルの構造を指定する必要はありません。既定のビルドで動きます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `LABELED...` | 必須 | 採点する JSONL（複数可） |
| `--out PATH` | — | ファイル別・グループ別の結果を保存する JSON |

## 結果の読み方

同じ検証局面を使っても、モデルごとに `mate_label` や `eval_label` の値が異なるため、採点から外れる局面が変わることがあります。各ファイルの `overall` の `lbl_loss` を比べる前に、採点件数と除外された局面が一致するか確認してください。値が小さいほど、実際の勝敗をよく予測できています。標準出力には入力ごとに全件数 `n_total`、採点件数 `n_scored(non-mate)`、勝率換算の尺度 `a_label`・`a_ref`、全件での符号一致率 `ref_ceiling(all,sign)` と次の表が出ます。

```
group                        n   lbl_loss   ref_loss   lbl_sgn   ref_sgn    wp_mae  spearman
overall                  44215     0.5XXX     0.5XXX    0.6XXX    0.7XXX    0.0XXX    0.8XXX
eval_band=0-150          ...
nyugyoku=black_entered   ...
```

`--out` を付けると同じ数値を JSON で書き出します（入力ごとの配列で、各要素に `groups` 配列を持ちます）。

| 列 | 読み方 |
|---|---|
| `n` | グループの採点件数 |
| `lbl_loss`・`ref_loss` | ラベルと保存教師値それぞれの WDL logloss（小さいほどよい） |
| `lbl_sgn`・`ref_sgn` | 実結果と符号が一致した割合。`評価値 >= 0` と `wdl >= 0.5` の真偽が一致すれば正解 |
| `wp_mae` | 較正後のラベルと保存教師値の勝率の平均絶対誤差 |
| `spearman` | `eval_label` と `eval_ref` の順位相関。2 件未満か分散が 0 なら表は `—`、JSON は `null` |

全体のほかに `eval_band`、`nyugyoku`、`in_check`、採点対象に 2 種類以上あれば `source` ごとに集計します。入玉の少ない検証データでも空のグループを増やさず、偏りを見つけやすいように、それぞれの分類を単独で使います。

`mate_ref` または `mate_label` が真の行と、保存教師値かラベルの絶対値が 30000 cp 以上の行は、勝率の較正を歪めるので較正と表の集計から除きます。空の入力や採点できる行が無い入力はエラーです。

JSON の `ref_ceiling_all` は詰みを含む全件での保存教師値の符号一致率です。表の `ref_sgn` と母数が違います。教師と比較するための目安で、ラベルの一致率がこの値を超えることもあります。datagap の `diag_strict.py` の `evalvs_result` に相当し、Floodgate で約 0.797、DL水匠の検証データで約 0.787 です。

## 勝率の較正

入力の `wdl`（実結果）、`eval_ref`、`eval_label` は手番側を基準にした形式です。NNUE の学習で評価値と合わせて使う実結果は探索深さに依存しません。これを正解として、`sigmoid(eval / a)` と `wdl` の交差エントロピーの平均（WDL logloss）を最小にします。引き分けも 0.5 のまま使います。WDL logloss は実際の勝率をそのまま予測したときに期待損失が最小になる指標です。

NNUE の FV_SCALE や DL の勝率尺度の違いが精度の差に見えないように、入力ファイルごとにラベルと保存教師値を別々に較正します。分類ごとの過適合を避けるため、分類をまたいで同じ尺度を使います。損失は `k = 1/a` について凸で、`a` が 10〜20000 cp の範囲を黄金分割探索します。乱数は使いません。

較正では softplus を使って損失を計算します。表に出す WDL logloss は、対数の発散を防ぐため、予測勝率を `[1e-7, 1 − 1e-7]` に制限してから計算します。

この変換は nnue_train の WRM 損失（`loss_kind=wrm`、目標値は `sigmoid((cp − offset)/scaling)`）と同じロジスティック関数を使います。WRM の offset・scaling・pow_exp の設定は引き継ぎません。

## メモリと出力先の保護

5〜20 万局面程度の検証データを想定し、入力ファイルごとに全件をメモリに読み込みます。

指定した全入力ラベル JSONL と同じ実体への出力を拒否します。
同一パス、symlink、hardlink、Windows の大小文字違いを検査し、拒否時は入力を変更しません。
衝突しない既存出力は上書きされます。同時アクセスや途中失敗時の制約は
[共通の出力保護](tools-reference.md#ラベル評価ツールの出力保護)を参照してください。
