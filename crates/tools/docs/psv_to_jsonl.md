# psv_to_jsonl — PSV の局面を JSONL で確認する

40 バイト固定長の PackedSfenValue（PSV）を、1 行に 1 局面の JSONL に変換します。教師データの確認やデバッグに使います。

## クイックスタート

```bash
cargo run --release -p tools --bin psv_to_jsonl -- \
  --input data.psv --output data.jsonl --limit 10000
```

この例では先頭 1 万件を読みます。出力は局面ごとのデータで、[jsonl_to_psv](jsonl_to_psv.md) が読む対局ログとは形式が違います。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `-o`、`--output PATH` | 必須 | 出力 JSONL |
| `--limit N` | `0` | 読み込むレコード数の上限。0 は全件 |
| `-v`、`--verbose` | off | 変換エラーの詳細を警告ログに出す。表示するには `RUST_LOG=warn` も設定する |

## 出力の読み方

| 項目 | 内容 |
|---|---|
| `sfen` | 復元した局面の SFEN |
| `score` | PSV の評価値 |
| `best_move` | `move16` を USI 表記にした指し手。指し手が無ければ `none` |
| `depth`・`nodes` | PSV に探索の深さとノード数が無いので、どちらも常に 0 |

`Processed` は読んだ件数、`Written` は書いた行数、`Errors` はレコードの解析や局面の復元に失敗して飛ばした件数です。入力末尾の不完全なレコードは数えません。Ctrl-C で中断すると処理済みの行が残ります。

## 出力先を開けないとき

出力には入力と別の通常ファイルを指定してください。同じパスや入力を指すハードリンク、出力先のシンボリックリンクは書き込み前に拒否します。既存の別ファイルは上書きします。`/dev/stdout`、`/dev/fd/N`、プロセス置換 `>(...)` も出力先がシンボリックリンクになる場合は使えません。
