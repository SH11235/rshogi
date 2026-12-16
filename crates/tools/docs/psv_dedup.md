# psv_dedup — 重複する局面の最初の 1 件を残す

PSV の各レコードの先頭 32 バイト（PackedSfen）から 64 ビットのハッシュを求め、同じハッシュの最初の 1 件だけを書き出します。完全一致が必要なときや入力が大きいときは [psv_dedup_partition](psv_dedup_partition.md) を使います。

## クイックスタート

```bash
cargo run --release -p tools --bin psv_dedup -- \
  --input "$SHOGI_DATA/teachers/source.psv" \
  --output "$SHOGI_DATA/teachers/unique.psv"
```

複数の入力はパス順に読みます。評価値や指し手が違っても先に読んだレコードが残ります。出力には入力と別の通常ファイルを指定してください。同じパスや入力を指すハードリンク、出力先のシンボリックリンクは書き込み前に拒否します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input FILES` | — | ファイル、ディレクトリ、glob をカンマ区切りで指定する。`--input-dir` とどちらか一方が必須 |
| `--input-dir DIR` | — | 入力を再帰的に探すディレクトリ。`--input` と排他 |
| `--pattern GLOB` | `*.psv` | ディレクトリから探すファイル名のパターン |
| `--output PATH` | 必須 | 重複を除いた PSV の保存先 |
| `--max-positions N` | `0` | 重複を除く前の入力件数の上限。全ファイル通算で、0 は全件 |
| `--describe-json` | off | 単独で指定し、引数の仕様を JSON で表示する |
| `--validate-only` | off | 処理を始めずに引数と入出力の指定を検査する |
| `--job-status-file PATH` | — | 進み具合と実行結果を記録するファイル |
| `--job-stop-file PATH` | — | 停止要求を知らせるファイル |

## 結果の読み方

`Input records` は読んだ件数、`Removed` は取り除いた件数と割合です。入力に 40 バイトの倍数でないファイルがあると処理前にエラーになります。

ハッシュが衝突すると、違う局面まで取り除くことがあります。メモリ使用量は異なる局面の数に比例します。事前に [psv_dedup_check](psv_dedup_check.md) で重複率を調べるか、[重複除去ツールの選び方](pack_tools.md#重複除去ツールの選び方) を参照してください。

## ほかのプログラムから呼ぶ

`--validate-only` は入力ファイルが 0 件ならエラーにし、処理件数から出力とメモリの大きさを見積もります。進み具合はレコード数で示します。入力ファイルの区切りと約 65,536 件ごとに停止要求を確認し、停止時は書き込み済みの部分を残します（`artifacts` の `complete: false`）。共通のオプションの使い方は [ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。
