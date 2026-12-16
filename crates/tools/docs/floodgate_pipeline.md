# floodgate_pipeline — Floodgate の棋譜の取得と局面の抽出

Floodgate（`wdoor.c.u-tokyo.ac.jp`）の公開棋譜を CSA で取得し、NNUE 学習用の局面を SFEN で書き出します。対局を観戦するときは `live-mirror` と [kifu_player](kifu_player.md) を組み合わせます。

## クイックスタート

```bash
cargo build --release -p tools --bin floodgate_pipeline
tool=./target/release/floodgate_pipeline
"$tool" fetch-ratings --min-rating 3900 --out high_rated.txt
"$tool" fetch-index --out 00LIST.floodgate
"$tool" download --index 00LIST.floodgate --date-from 2026-03-10 \
  --player-file high_rated.txt --concurrency 16
"$tool" extract --min-rating 3900 --max-ply 32 --out "$SHOGI_DATA/teachers/sfens.txt"
```

- 保存先の `$SHOGI_DATA/teachers` を用意してください。棋譜は `logs/x` に保存します。少量で試すには `download` に `--limit 10` を足します。
- `download` は対局者のどちらかが一覧に合えば取得します。`extract` は保存先の全棋譜を調べ、上の例では棋譜に記録された両者のレートがともに 3900 以上の対局だけを使います。
- 初期局面が 1 です。`--max-ply 32` では初期局面から 31 手指した後までを取り出します。

## オプション

### fetch-ratings

| オプション | デフォルト | 説明 |
|---|---|---|
| `--url URL` | — | レート表の URL。省くと日本時間の当日から 7 日前まで順に探し、最初に取れた日次ページを使う |
| `--min-rating N` | `3900` | 一覧に載せるレートの下限（0 以上の整数） |
| `--out PATH` | `high_rated_players.txt` | 1 行に 1 人ずつ `名前<TAB>レート` を書く |

日次ページは `/shogi/x/rating/players-floodgate-YYYYMMDD.html` です。

### fetch-index

| オプション | デフォルト | 説明 |
|---|---|---|
| `--root URL` | `https://wdoor.c.u-tokyo.ac.jp/shogi/x/` | 棋譜一覧の取得元 |
| `--out PATH` | `00LIST.floodgate` | 棋譜一覧の保存先 |

### download

| オプション | デフォルト | 説明 |
|---|---|---|
| `--index PATH` | `00LIST.floodgate` | `fetch-index` で取得した棋譜一覧 |
| `--root URL` | `https://wdoor.c.u-tokyo.ac.jp/shogi/x/` | CSA の取得元 |
| `--out-dir DIR` | `logs/x` | 一覧の絶対パスの最後の `/x/` より後を相対パスにして保存する |
| `--limit N` | — | 絞り込み後の先頭 N 件だけを対象にする。取得済みも含む |
| `--date-from YYYY-MM-DD` | — | この日以降の対局に絞る |
| `--date-to YYYY-MM-DD` | — | この日以前の対局に絞る |
| `--player-file PATH` | — | 対局者の一覧（1 行 1 名、または `fetch-ratings` の出力）。少なくとも片方の名前に一覧の文字列を含む対局を取得する |
| `--concurrency N` | `8` | 並列に取得する数。0 の場合は Rayon が自動決定する（`RAYON_NUM_THREADS` が正の整数ならその値、通常は利用可能な並列数） |

### live-mirror

| オプション | デフォルト | 説明 |
|---|---|---|
| `--out-dir DIR` | 必須 | 当日（日本時間）の CSA の保存先。wdoor のファイル名を保つ |
| `--interval SECS` | `10` | 進行中の対局を再取得する間隔（秒、1 以上） |
| `--watch NAMES` | — | 対局者名などファイル名の一部で絞る（カンマ区切り、部分一致）。省くと当日の全対局 |
| `--root URL` | `https://wdoor.c.u-tokyo.ac.jp/shogi/x/` | HTTP で対局一覧と CSA を取得する場所 |
| `--once` | off | 動作確認用に 1 回だけ巡回する。`--push` は無視する |
| `--push` | off | MONITOR2 の着手通知に合わせて HTTP で CSA を取得する |
| `--login-name NAME` | `rshogi-mirror` | `--push` のときだけ使う観戦用のログイン名 |

### extract

| オプション | デフォルト | 説明 |
|---|---|---|
| `--root DIR` | `logs/x` | CSA を探すディレクトリ。サブディレクトリも読む |
| `--out PATH` | `sfens.txt` | SFEN の出力先。`-` は標準出力、`.gz` は gzip 圧縮 |
| `--mode MODE` | `all` | `initial` は初期局面、`all` は全局面、`nth` は指定した手数の局面 |
| `--nth LIST` | — | `--mode nth` のときだけ使う手数（カンマ区切り）。`--nth` を省略すると抽出は 0 件。空文字列はエラー |
| `--mirror-dedup` | off | 左右反転した局面を同一視し、正規化した SFEN を重複なく書く |
| `--emit-mirror` | off | 元の局面に続けて左右反転した局面も書く。`--mirror-dedup` を付けると無効 |
| `--min-ply N` | `1` | 抽出する手数の下限（初期局面が 1） |
| `--max-ply N` | `0` | 抽出する手数の上限。0 は無制限 |
| `--per-game-cap N` | `0` | 1 局から実際に書き出す行数の上限。重複除去後の行や反転分も数える。0 は無制限 |
| `--min-rating N` | `0` | 両者のレートの下限。0 は制限なし。正の値では片方でもレートが無い局を除く |

## 進行中の対局を観戦する

別々の端末で次の 2 つを動かします。ミラーを止めるときは Ctrl-C を押します。

```bash
# 端末 1
./target/release/floodgate_pipeline live-mirror --out-dir ./wdoor-live \
  --watch RAMU_TF,Suisho --interval 10 --push 2>live-mirror.log

# 端末 2
cargo run --release -p tools --bin kifu_player -- --csa ./wdoor-live --live 5
```

`kifu_player` はファイル名末尾の 14 桁から日時を読み、日付順の表示や `date:` での検索に使います。両方をまとめて起動する `watch.sh`・`watch.ps1` の例は [観戦用スクリプト](../../../docs/examples/floodgate/README.md) にあります。

### 着手通知と更新間隔

- 通常は日別の対局一覧を約 60 秒ごとに調べます。`--interval` がそれより長いときは巡回ごとです。組み合わせは毎時 00 分と 30 分に決まります。
- wdoor の CSA は開始時に作られ、対局中も追記されます。`Last-Modified` は秒単位で、条件付き GET では同じ秒の追記を 304 応答で見落とすため、毎回全文（数十 KB）を取得します。追記だけなので同じサイズなら書き込みを省きます。一時ファイルを完成させてから置き換えるため、ビューアに転送途中の内容は見えません。
- `--push` では `wdoor.c.u-tokyo.ac.jp:4081` に観戦ログインし、`%%LIST` で進行中の対局を探します。手元に空でない未終局の CSA がある対局だけに `%%MONITOR2ON` を送ります。以前の実行で保存した CSA も対象です。着手の配信には評価値コメント（`'**`）が無いため、通知時点でコメントまで反映された HTTP の CSA を使います。MONITOR2 のスナップショットは保存しません。
- 接続中も `max(--interval, 60)` 秒ごとに HTTP で確認します。ログイン失敗や TCP 切断時は警告を出して `--interval` ごとの取得に戻り、待ち時間を 5 秒から最大 60 秒まで延ばしながら再接続します。つながると通知での更新に戻ります。
- 上の例では `live-mirror.log` の `MONITOR2 接続完了` と `push 更新` を確認します。着手後おおむね 1 秒以内に手元の CSA が評価値コメント込みで更新されるのが目安です。画面への反映にはビューアの再読み込み間隔もかかります。

## 指定した手数だけを取り出す

```bash
./target/release/floodgate_pipeline extract --mode nth --nth 1,11,21 --out -
```

初期局面、10 手後、20 手後の順に 1 行 1 局面で表示します。どのモードでも手数の上下限が効きます。

## 結果の読み方と再実行

- `download` の `new` は新規取得、`already existed` は保存済みです。既存の CSA は上書きしません。転送には一時ファイルを使い、途中で失敗した棋譜は残しません。個別の取得に失敗しても終了コードは 0 なので、標準エラー出力に `download errors` があれば同じ条件で再実行してください。
- `live-mirror` は `'$END_TIME:` を検出した棋譜を再取得しません。前回保存した終局済みの棋譜も同じです。約 1 時間変化が無い対局は中断とみなして追跡を止め、部分棋譜を「勝敗不明」のまま残します。
- `extract` は標準エラー出力に局面数と対局数を出します。局面数は書き込んだ行数、対局数は重複を除く前に候補があった局数です。指し手を局面に適用できないときは、その手の前までを使います。読み取り・解析エラーで飛ばしたファイル数、レート不足と記録なしの局数、重複除去後の件数も条件に応じて表示します。

### 抽出順とメモリ

パス順に並べた棋譜を 128 局ずつ並列に解析し、入力順に書き出します。パス一覧の大きさは棋譜数に比例しますが、通常は全局面をメモリに保持しません。

`--mirror-dedup` は正規化した SFEN の集合を保持するので、メモリ使用量が重複除去後の局面数に比例します。数千万〜億局面ではこの指定を外し、必要に応じて抽出後に外部ソートで重複を除いてください。PSV に変換済みなら [psv_dedup_partition](psv_dedup_partition.md) でディスクを使って完全一致の重複を除けます。

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| ミラーの更新が遅い | 取得は 1 件ずつで、タイムアウトは 1 件 30 秒。対局が多く巡回が間隔を超える日は `--watch` で絞るか間隔を長くする |
| 抽出前にエラーになる | ディレクトリを列挙できない場合は部分的に続行しない。アクセス権を確認し、`--out` には入力と同じファイル（ハードリンクを含む）やシンボリックリンクを指定しない |

Floodgate は HTTP でのアクセスを 301 で HTTPS に転送します。`--root` に HTTP を指定しても転送に従いますが、既定では直接 HTTPS を使います。
