# merge_psv — 複数の PSV を順に結合する

複数の PSV を各ファイルの行順を保って 1 本にまとめます。[split_psv](split_psv.md) で分割したファイルをつなぎ直すときにも使えます。

## クイックスタート

```bash
cargo run --release -p tools --bin merge_psv -- \
  --input-dir "$SHOGI_DATA/teachers/shards" --pattern 'train_*.bin' \
  --output "$SHOGI_DATA/teachers/merged.psv"
```

出力先は入力の検索範囲から外してください。出力には入力と別の通常ファイルを指定してください。同じパスや入力を指すハードリンク、出力先のシンボリックリンクは書き込み前に拒否します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input FILES` | — | ファイルをカンマ区切りで結合順に指定する。`--input-dir` とどちらか一方が必須 |
| `--input-dir DIR` | — | 入力ディレクトリ。`--input` と排他 |
| `--pattern GLOB` | `*.bin` | `--input-dir` でファイル名に照合するパターン |
| `--recursive` | off | `--input-dir` の下のディレクトリも探す |
| `-o`、`--output PATH` | 必須 | 結合した PSV の保存先 |
| `--write-chunk-records N` | `1000000` | 一度に読み書きする局面数（1〜13421772、最大 512 MiB） |
| `--describe-json` | off | 単独で指定し、引数の仕様を JSON で表示する |
| `--validate-only` | off | 処理を始めずに引数と入出力の指定を検査する |
| `--job-status-file PATH` | — | 進み具合と実行結果を記録するファイル |
| `--job-stop-file PATH` | — | 停止要求を知らせるファイル |

## 結合順を決める

`--input-dir` は既定では直下の通常ファイルだけを探します。接頭辞と拡張子が同じファイル同士では、拡張子を除いた末尾の ASCII 数字列がどちらも `u64` に収まる場合に数値順で並べます。例えば `train_2.bin` が `train_10.bin` より先です。数値が等しい場合や数値で比較できない場合はファイル名順、同名ならパス順です。

順序を自分で決めるには、次のようにファイルを並べます。

```bash
cargo run --release -p tools --bin merge_psv -- \
  --input second.psv,first.psv -o merged.psv
```

## 結果の確認

入力を一定件数ずつ読み、完全な 40 バイトのレコードを順に書きます。各ファイルの末尾にある 40 バイト未満の端数は無視します。警告を確認するには `RUST_LOG=warn` を設定してください。出力のサイズは各入力の完全なレコード数の合計の 40 倍です。[結合の使用例](pack_tools.md#merge_psv) も参照してください。

## ほかのプログラムから呼ぶ

進み具合は局面数で示します。`--write-chunk-records` 件ごとに停止要求を確認し、停止すると結合済みの部分を残します（`artifacts` の `complete: false`）。`--validate-only` では出力先の親ディレクトリも作りません。共通のオプションの使い方は [ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。
