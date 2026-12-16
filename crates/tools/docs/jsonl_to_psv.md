# jsonl_to_psv — 対局ログから教師局面を作る

[tournament](tournament.md) などの対局ログ（JSONL）から、指す前の局面、実際の指し手、評価値、勝敗をまとめた PSV を作ります。

## クイックスタート

```bash
cargo run --release -p tools --bin jsonl_to_psv -- \
  --input-dir runs/selfplay --pattern '*.jsonl' \
  --output "$SHOGI_DATA/teachers/selfplay.psv"
```

評価値が無い手は既定で飛ばします。後で [rescore_psv](rescore_psv.md) で評価し直すなら `--missing-score zero` を加えて残せます。出力には入力と別の通常ファイルを指定してください。同じパスや入力を指すハードリンク、出力先のシンボリックリンクは書き込み前に拒否します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input FILES` | — | ファイル、ディレクトリ、glob をカンマ区切りで指定する。`--input-dir` とどちらか一方が必須 |
| `--input-dir DIR` | — | 入力を再帰的に探すディレクトリ。`--input` と排他 |
| `--pattern GLOB` | `*.jsonl` | ディレクトリから探すファイル名のパターン |
| `-o`、`--output PATH` | 必須 | 教師局面を書き出す PSV |
| `--missing-score MODE` | `skip` | 評価値の無い手を `skip` で除き、`zero` で 0 として残す |
| `--max-games N` | `0` | 1 件以上出力した対局数の上限（全ファイル通算）。0 は全件 |

## ログと PSV の対応

パス順にファイルを読み、同じファイルの `move` 行と `result` 行を `game_id` で対応付けます。結果が届くまで各対局の局面を保持し、結果が届いた順に対局単位で書き出します。

- `move` 行には `ply` も必須ですが、PSV の局面と手数には `sfen_before` を使います。手数は 0〜65535 に収めます。
- 指し手には `move_usi` を使います。`side_to_move`（`b`・`w`）が局面と違う手、パス、非合法手などは `Move errors` に数えて除きます。
- `eval.score_cp` を優先し、−10000〜10000 に収めます。無ければ `eval.score_mate` の正・負・0 に応じて 10000・−10000・0 を使います。
- `black_win`・`white_win`・`draw` は各局面の手番の勝ちを 1、負けを −1、引き分けを 0 として記録します。

## 出力されなかった対局と行を調べる

変換後は `Summary` の `Games seen`（結果行数）、`Games written`（出力局数）、`Positions written`（出力局面数）と次の件数を確認してください。壊れた行を飛ばしても変換は続きます。

| 表示 | 除いたもの |
|---|---|
| `Skipped missing score` | 評価値が無く `skip` で除いた手 |
| `Skipped terminal move` | `resign`・`win`・`timeout`・`illegal`・`none` |
| `Skipped error games` | `error: true` の対局 |
| `Skipped in-progress` | `in_progress`・`interrupted`・`censored` などの未決の対局 |
| `Orphan games` | 局面が残っているのに結果行が無い対局。対局ごと除く |
| `Truncated tail lines` | 改行が無く、先頭の空白に続いて `{` から始まる壊れた最終行。そのファイルの読み込みを終える |
| `Corrupt lines` | 不正な UTF-8 や JSON として読めない行。警告は各ファイルの先頭 5 件まで |
| `Parse errors` | JSON として読めても必須項目や型が合わない行。未知の `type` は数えずに無視する |

旧形式の CSA ログでは `draw` でも理由が `interrupted`・`censored` なら未決として除きます。明示された `source` が CSA 以外ならこの補正はしません。旧形式の `draw` と `max_moves` の組は引き分けと打ち切りを区別できないため、引き分けとして残します。

## 関連資料

[評価値の欠損とログの破損](pack_tools.md#jsonl_to_psv)
