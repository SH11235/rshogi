# split_psv — PSV を局面数か容量で分割する

PSV の行順を保って、指定した局面数か容量ごとに連番のファイルに分けます。入力全体をメモリに載せずに処理します。

## クイックスタート

```bash
cargo run --release -p tools --bin split_psv -- \
  --input "$SHOGI_DATA/teachers/source.psv" \
  --output-prefix "$SHOGI_DATA/teachers/shards/train" \
  --records-per-file 100000000
```

この例では 1 億局面ごとに `train_000.bin`、`train_001.bin`、… を作ります。同名のファイルは上書きするので、実行ごとに専用の出力先を用意してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `--output-prefix PATH` | 必須 | ディレクトリを含む出力名の接頭辞 |
| `--records-per-file N` | — | 1 ファイルの局面数（1 以上）。`--bytes-per-file` とどちらか一方が必須 |
| `--bytes-per-file SIZE` | — | 1 ファイルの容量（40 バイト以上）。数値部分は整数に限る。`--records-per-file` と排他 |
| `--write-chunk-records N` | `1000000` | 一度に読み書きする局面数（1〜13421772、最大 512 MiB） |
| `--start-index N` | `0` | 最初のファイル番号 |
| `--digits N` | `3` | 番号の最小桁数。`0` は `1` として扱い、足りない桁は左に 0 を補う |
| `--suffix STR` | `.bin` | 番号の後に付ける文字列 |
| `--describe-json` | off | 単独で指定し、引数の仕様を JSON で表示する |
| `--validate-only` | off | 処理を始めずに引数と入出力の指定を検査する |
| `--job-status-file PATH` | — | 進み具合と実行結果を記録するファイル |
| `--job-stop-file PATH` | — | 停止要求を知らせるファイル |

## 容量で分ける

`--records-per-file 100000000` は `--bytes-per-file 4GB` と同じです。小数は使えないので、例えば 1.5 GB は `1500MB` と指定します。単位を省くとバイト数として読みます。`KB`・`MB`・`GB`・`TB` は 1000 倍ずつ、`KiB`・`MiB`・`GiB`・`TiB` は 1024 倍ずつです。単位の大文字と小文字は区別せず、末尾の `B` も省けます。

指定容量は 40 バイトの倍数に切り下げます。入力末尾の不完全なレコードは無視します。警告を確認するには `RUST_LOG=warn` を設定してください。分割したファイルをつなぎ直すには [merge_psv](merge_psv.md) を使います。

## 出力が途中までしかないとき

入力と同じ出力パスになる指定は親ディレクトリを作る前に拒否します。各ファイルを開くときにも、入力と同じ実体を指すハードリンクや出力先のシンボリックリンクを拒否します。それまでに作ったファイルは残ります。

## ほかのプログラムから呼ぶ

`--job-status-file` と `--job-stop-file` には、`--start-index` 以降の分割ファイル名に当たるパスを指定できません。実際に作る最後のファイルより大きい番号も対象です。

進み具合は局面数で示し、`--write-chunk-records` 件ごとに停止要求を確認します。書き終えたファイルはそのまま残り、最後のファイルは途中までのことがあります。`artifacts` には出力名の接頭辞を `complete: false` で記録します。共通のオプションの使い方は [ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。
