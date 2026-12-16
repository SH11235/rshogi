# spsa_stats_to_plot_csv — SPSA の統計をグラフ用の CSV に変換

[spsa](spsa.md) の対局統計から、勝敗率、得点の推移、パラメータの更新量をまとめた CSV を作ります。

## クイックスタート

```bash
cargo run --release -p tools --bin spsa_stats_to_plot_csv -- \
  stats.csv --output-csv stats.plot.csv --window 8
```

シード別の統計、旧 v3 の集計済み統計、`spsa --dispatch async` の `stats.csv` に対応します。`values.csv` と v4 のバッチ統計は使えません。出力先のディレクトリは先に作ってください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `INPUT_CSV` | 必須 | 入力の統計 CSV。ヘッダで形式を判定する |
| `--output-csv PATH` | 入力名に `.plot.csv` を追加 | 保存先。入力が `stats.csv` なら省略時は `stats.csv.plot.csv` |
| `--window N` | `8` | `score_rate` の移動平均に使う行数（1 以上） |

## 出力の読み方

| `mode` | 1 行の単位 | `score_rate` |
|---|---|---|
| `seed` | 1 シードの 1 反復 | `step_sum` ÷ `games` |
| `aggregate` | 複数シードをまとめた 1 反復 | `step_sum_mean` ÷ `games_per_seed` |
| `async` | 先後を入れ替えた 1 ペア（2 局） | `result` ÷ 2 |

- `games` または `games_per_seed` が 0 の行では、各率の計算に分母 1 を使います。累積局数が 0 の間は `cumulative_score_rate` が 0 になります。
- `plus_win_rate`・`minus_win_rate`・`draw_rate` はそれぞれの勝率と引き分け率です。`score_rate` は 1 局あたりの得点です。
- `cumulative_score_rate` は先頭から各行の局数で重みを付けた平均、`rolling_score_rate` は現在の行を含む直近の行の単純平均です。指定した幅に届くまでは、そこまでの行で平均します。
- 非同期では `iteration` に `completed_pairs`、`total_games` にその 2 倍が入ります。更新係数がパラメータごとに異なるため、`a_t`・`c_t`・`grad_scale`・`grad_scale_std` は空欄です。
- シード別と非同期では `avg_abs_shift`・`avg_abs_update`・`max_abs_update` を入力から写します。集計済みの形式ではこの 3 列と `a_t`・`c_t` が空欄です。

## うまくいかないとき

- 認識できないヘッダや列数の違う行はエラーです。集計済みの形式では `step_sum_variance` と `grad_scale_variance` の列も要ります。空欄なら 0 として扱います。
- 入力と同じファイルへの出力は、ハードリンクやシンボリックリンクを経由する場合も拒否します。出力先がシンボリックリンクならリンク先が別のファイルでも使えません。
- 出力先と同じディレクトリに一時ファイルを作り、全行の変換と書き込みの完了（flush）を確認してから出力を置き換えます。途中の不正な行で失敗しても、入力と既存の出力を残し、一時ファイルを削除します。
