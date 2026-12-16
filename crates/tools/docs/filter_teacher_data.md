# filter_teacher_data — 教師局面の絞り込みと評価値の集計

PSV から手数、評価値、王手の有無で局面を絞り込み、残した評価値を指定範囲に収めます。PSV を書き出さずに統計だけを確認することもできます。

## クイックスタート

```bash
cargo run --release -p tools --bin filter_teacher_data -- \
  --input teacher.psv --output filtered.psv \
  --score-abs-max 30000 --score-clip 2500 --stats stats.json
```

この例では評価値の絶対値が 30000 を超える行を除き、残った評価値を −2500〜2500 に収めます。ちょうど ±30000 の行は残ります。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `-o`、`--output PATH` | — | 抽出結果の PSV。`--stats-only` を付けないときは必須 |
| `--filter-in-check` | off | 王手がかかっている局面を除く |
| `--score-abs-max N` | — | 評価値の絶対値が N を超える行を除く（1〜32767） |
| `--score-clip N` | — | 残った評価値を ±N の範囲に収める（1〜32767） |
| `--ply-min N` | — | `game_ply` が N 未満の行を除く（0〜65535） |
| `--stats PATH` | — | 統計を JSON で保存する |
| `--stats-only` | off | 統計だけを集計する。PSV は書き出さず、`--stats` で統計 JSON を保存できる |
| `--histogram` | off | ヒストグラムを作り、分位点を表示する。メモリ使用量が増える |
| `-t`、`--threads N` | `0` | 王手を調べるときのスレッド数。0 は自動 |
| `--limit N` | `0` | 入力の先頭から処理する件数。0 は全件 |
| `--target-scale X` | — | 飽和率の計算に使う正の値 |
| `--describe-json` | off | 単独で指定し、引数の仕様を JSON で表示する |
| `--validate-only` | off | 処理を始めずに引数と入出力の指定を検査する |
| `--job-status-file PATH` | — | 進み具合と実行結果を記録するファイル |
| `--job-stop-file PATH` | — | 停止要求を知らせるファイル |

## 統計だけを調べる

```bash
cargo run --release -p tools --bin filter_teacher_data -- \
  -i teacher.psv --stats-only --histogram --target-scale 600 --stats stats.json
```

手数、評価値の絶対値、王手の順で調べ、最初に当てはまった理由で除外します。王手の判定に必要な局面を復元できないときはデコードエラーとして除きます。`--stats-only` でも指定した条件を適用します。王手判定と分位点の集計をまとめて行うと時間がかかるときは、抽出後の PSV に対して `--stats-only --histogram` を実行してください。

## 統計の読み方

抽出前、抽出後、クリップ後の評価値の分布を比べられます。`--histogram` を付けると 50・90・99 パーセンタイルを表示します。`--target-scale` を指定すると、クリップ後の評価値で `sigmoid(score / scale)` を計算し、0.05 未満または 0.95 超の行の割合を飽和率として示します。

## 出力先と入力の端数

出力には入力と別の通常ファイルを指定してください。同じパスや入力を指すハードリンク、出力先のシンボリックリンクは書き込み前に拒否します。PSV と統計 JSON が同じパスや実体になる指定も拒否します。既存の別ファイルは上書きします。入力末尾の 40 バイト未満の端数は警告して無視します。

`--stats-only` では、`--output` と入力・統計 JSON との衝突は検査しません。ただし、指定した `--output` が `--job-status-file` または `--job-stop-file` と衝突するとエラーになります。

## ほかのプログラムから呼ぶ

進み具合はレコード数で示します。停止要求は Ctrl-C と同じ扱いで、そこまでの PSV と統計 JSON が残ります（`artifacts` の `complete: false`）。停止でも終了コードは 0 なので、状態ファイルの `outcome` で完了と区別してください。共通のオプションの使い方は [ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。
