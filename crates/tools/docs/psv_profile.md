# psv_profile — PSV の入玉と勝敗の分布を調べる

PSV 教師データを読み、手数ごとに入玉・宣言・勝敗の分布を集計します。シャッフル前の棋譜順の PSV なら、対局ごとに宣言勝ちかどうかも調べられます。入力は書き換えません。

## クイックスタート

```bash
cargo run --release -p tools --bin psv_profile -- \
  --ply-bin 20 --threads 8 --json profile.json "$SHOGI_DATA"/teachers/dataset/*.bin
```

- まず表示の先頭の `continued` を見ます。棋譜順なら 100% に近く、シャッフル済みなら 0% に近くなります。
- 棋譜順と分かっているときだけ、上のコマンドに `--games` を足します。ファイルの境目で対局は必ず切れます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `INPUTS...` | 必須 | 集計する PSV（複数可）。ファイルごとに独立して読む |
| `--games` | off | 棋譜順の入力を対局に分け、終局を集計する |
| `--ply-bin N` | `10` | 手数の集計幅（1〜65535） |
| `--entering-king-rule RULE` | `CSARule27` | 宣言の判定に使う USI の EnteringKingRule。`CSARule24` / `CSARule27` / `CSARule24H` / `CSARule27H` / `TryRule` / `NoEnteringKing` |
| `--json PATH` | — | 集計結果の保存先。入力と同じ実体（ハードリンクを含む）や、出力自体がシンボリックリンクの場合は不可 |
| `--threads N` | `0` | 局面の展開と判定の並列数（0 は全コア） |
| `--describe-json` | off | 引数と入出力の仕様を JSON で表示する。単独で指定する |
| `--validate-only` | off | 処理を始めずに実行条件を検査する |
| `--job-status-file PATH` | — | 進みと終了状態を書くファイル |
| `--job-stop-file PATH` | — | 停止要求を受け取るファイル |

## 局面の集計

手数（`game_ply`）の帯ごとと全体（`all`）で、局面数（`records`）と次の値を表示します。

| 列 | 意味 |
| --- | --- |
| `entered%` | 入玉の局面。先手玉が 1〜3 段目、または後手玉が 7〜9 段目 |
| `black%` / `white%` / `both%` | 入玉の内訳 (先手玉だけ・後手玉だけ・両方) |
| `advancing%` | 入玉ではなく、どちらかの玉が 4〜6 段目 ([`psv_gate_by_king_zone`](psv_gate_by_king_zone.md) の `advancing` と同じ) |
| `declarable` | 手番側がその局面で宣言できる (`--entering-king-rule` の条件をすべて満たす) 局面の数。`TryRule` では「トライの手がある」局面の数 |
| `win%` / `draw%` / `loss%` | `game_result` (手番側から見た勝敗) |

## 対局の集計

同じファイルで直前の行より手数がちょうど 1 増え、勝敗の符号が反転した行（引き分け同士も含む）の割合が `continued` です。分母は全行数です。`--games` ではこの条件を満たさない行を新しい対局の先頭とします。盤面は照合しないので、別の対局が偶然つながることがあります。シャッフル済みの入力では対局の集計に意味がありません。

対局の最後の局面 (手番側から見た勝敗を `r` とする) から、終局を次のように分けます。

| 列 | 判定 |
| --- | --- |
| `decl_marked` | `r` が勝ちで、bestmove が YaneuraOu の `MOVE_WIN` (move16 = `0x183`) |
| `decl_now` | `r` が勝ちで、手番側がその局面で宣言できる |
| `decl_next` | `r` が負けで、記録された bestmove を指すと相手が宣言できる局面になる |
| `other_decisive` | 上のどれでもない勝敗 (投了・詰み・最大手数での勝敗の割当など) |
| `draw%` | `r` が引き分け |

最初に引き分けを判定します。勝ちの場合、宣言の印があれば `decl_now` より `decl_marked` を優先します。宣言勝ちの判定は記録された bestmove が正しく指されたという前提で、bestmove が非合法なら `decl_next` にしません。

対局の行は最後の局面の手数で分け、`entered_games%` は入玉の局面 (先後どちらか) を 1 つ以上含む対局、
`black_win%` / `white_win%` はそれぞれ先手・後手が勝った対局の割合です。`start_ply` は最初の局面の手数で分けた対局数です。

## JSON

`--json` の出力は `inputs` (UTF-8 でないパスは置換文字 U+FFFD で書く)・`entering_king_rule`・`ply_bin` と、`profile` (`records`・`continued_records`・`totals`・
`by_ply`・`games`) を持ちます。`by_ply[i]` と `games.by_end_ply[i]`・`games.by_start_ply[i]` は手数
`i * ply_bin` から `(i + 1) * ply_bin - 1` の帯で、値はすべて百分率ではなく件数です。`--games` を付けないと `games` は `null` です。

## メモリと停止

一度に読むのは 262,144 局面ずつです。ピークメモリは入力件数によりません。

GUI やスクリプトから呼ぶための `--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` は
[ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。

進みはレコード数です。停止要求は約 26 万レコードの区切りで見て、集計の表示も `--json` の書き出しもせずに終わります。
`--validate-only` は、全部の入力の有無と大きさを先に確かめます（局面の中身は実行時に確かめます）。

## うまくいかないとき

サイズが 40 バイトの倍数でない入力は、ファイル名とサイズを表示して停止します。次のレコードでは、ファイル名と
ファイル内のレコード番号 (0 始まり) を表示して停止します。不正な局面を含む PSV は、先に
[`validate_psv`](validate_psv.md) で除いてから集計してください。

- 局面を展開できない、または将棋のルール上ありえない局面 (`validate_psv` と同じ検査: 玉の有無・駒数・行き所のない駒・二歩・手番でない側への王手)
- `game_result` が -1・0・1 以外
