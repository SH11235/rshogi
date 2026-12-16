# kifu_publish — 棋譜と大会情報の公開

rshogi の棋譜サーバー（`rshogi-csa-server-workers`）へ棋譜を公開します。公開した棋譜は一覧・検索・単局 API に載り、ビューアから閲覧できます。

## クイックスタート

```bash
cargo build --release -p tools --bin kifu_publish
./target/release/kifu_publish csa --input game.csa --event WCSC35 --dry-run
```

- まず `--dry-run` で変換結果を確かめます。送信しないので接続先もトークンも不要です。公開するときは [接続先と認証](#接続先と認証) を設定し、`--dry-run` を外します。
- 送り直すときは `jsonl` の `--event`、開始時刻を補う `csa` の入力一式と `--fallback-start-time` を変えないでください。本文が変わると同じ対局が別の ID で登録されます。
- 以下の例では `./target/release/kifu_publish` を `kifu_publish` と書きます。

| サブコマンド | 入力 | サーバーへの送り方 |
|---|---|---|
| `wdoor` | `csa_client` の棋譜ディレクトリ | 対局 ID だけを送り、サーバーが wdoor から棋譜を 1 回取得する |
| `jsonl` | `tournament` / `csa_client` の JSONL | wdoor 形式の CSA に変換して本文を送る |
| `csa` | CSA ファイル / ディレクトリ | サーバーが読める形に正規化して本文を送る（Shift_JIS 可） |
| `kif` | 電竜戦の KIF ファイル / ディレクトリ | CSA に変換して本文を送る |
| `event` | イベントの正式名称・公式リンクなど | イベントのメタデータを登録する（棋譜は送らない） |

## オプション

### 共通

| オプション | デフォルト | 説明 |
|---|---|---|
| `--api-base URL` | — | `/api/v1` まで含む HTTPS の URL。省くと環境変数 `RSHOGI_API_BASE` を使う。HTTP はローカル開発用に限る |
| `--interval-ms N` | `1000` | リクエストの間隔（ミリ秒、0 以上） |
| `--dry-run` | off | 送信せず内容を確認する。`--out-dir` と使うときはサブコマンドの後に書く |

`jsonl`・`csa`・`kif`・`event` の `--event` は、サーバーが前後の空白を除いてから検査します。100 文字以内で、制御文字は使えません。空の場合、棋譜の送信では大会名の指定なしとして扱われ、`event` での大会情報登録ではエラーになります。

### wdoor

| オプション | デフォルト | 説明 |
|---|---|---|
| `--records-dir DIR` | 必須 | `csa_client` の棋譜ディレクトリ。直下の CSA から対局 ID を集める |
| `--archive-dir DIR` | — | wdoor に無い棋譜を補う wdoor 版 CSA の保存先 |

### jsonl

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input <FILE>` | 必須 | `tournament` のペアファイルまたは `csa_client` の 1 局ごとの JSONL（`.gz` 可） |
| `--event <LABEL>` | 必須 | 一覧に出す大会名など。CSA の `$EVENT:` にも書く |
| `--game-id <N>` | — | この `game_id`（0 以上の整数）の局だけを送る。省略時は `result` 行のある全局。`tournament` の `game_id` はペアファイルごとの連番 |
| `--out-dir <DIR>` | — | `--dry-run` 専用。標準出力の代わりに `<DIR>/<入力名>-<game_id>.csa` を書く。省略すると、変換に成功した 2 局目を標準出力に書こうとした時点でエラー終了する。同名ファイルは上書きする |

### csa

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input <FILE\|DIR>` | 必須 | CSA ファイル、またはディレクトリ。ディレクトリなら配下（サブディレクトリを含む）の `*.csa` をファイル名順に全部送る。`._` で始まるファイル（macOS が ZIP に入れるリソースフォーク）は無視する |
| `--event <LABEL>` | 必須 | 一覧に出す大会名など |
| `--fallback-start-time <"YYYY/MM/DD HH:MM:SS">` | — | `$START_TIME` が無い棋譜に入れる仮の開始時刻（JST）。同じディレクトリ・同じ回戦の最早時刻が優先。どちらも無ければ送らない |
| `--out-dir <DIR>` | — | `--dry-run` 専用。正規化した CSA を、入力と同じ相対パスで `<DIR>` の下に書く。`<DIR>` は空（または未作成）でなければエラーになる（前回の出力が混ざったまま検証・投入されるのを防ぐため） |

### kif

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input <FILE\|DIR>` | 必須 | KIF ファイル、またはディレクトリ（配下の `*.kif` をファイル名順に全部。`._` で始まるファイルは無視） |
| `--event <LABEL>` | 必須 | 一覧に出す大会名など |
| `--out-dir <DIR>` | — | `--dry-run` 専用。変換した CSA を、入力と同じ相対パス（拡張子は `.csa`）で `<DIR>` の下に書く。`<DIR>` は空（または未作成）でなければエラーになる |

### event

| オプション | デフォルト | 説明 |
|---|---|---|
| `--event <LABEL>` | 必須 | 対象のイベント。棋譜を送るときの `--event` と同じ文字列（前後の空白は除かれる） |
| `--title <TEXT>` | 必須 | 正式名称（200 文字まで） |
| `--organizer <TEXT>` | — | 主催（200 文字まで） |
| `--official-url <URL>` | — | 大会の公式ページ。`https://` か `http://` で始まる URL（500 文字まで）。ユーザー情報つき（`https://user@host/`）は不可 |
| `--kifu-source-url <URL>` | — | 棋譜の配布元ページ。同上 |
| `--terms-note <TEXT>` | — | 利用条件の要約（1 行、1000 文字まで） |

## 接続先と認証

管理トークンは環境変数 `RSHOGI_ADMIN_TOKEN` に設定してください。シェル履歴やプロセス一覧に残さないよう、ツールは引数では受け取らず、ログやエラーにも表示しません。

```bash
export RSHOGI_API_BASE=https://example.org/api/v1
# サーバーの ADMIN_API_TOKEN を入力する
read -rs RSHOGI_ADMIN_TOKEN
export RSHOGI_ADMIN_TOKEN
```

- `http://` は `localhost`・`127.0.0.1`・`[::1]` だけで使えます。他のホストではトークンが平文で流れるため、起動時にエラーになります。
- 別のホストにトークンを送らないよう、リダイレクトには従いません。3xx が返った局は失敗です。HTTP のタイムアウトは 60 秒です。

## `wdoor` で Floodgate の対局を取り込む

```bash
kifu_publish wdoor --records-dir ~/floodgate/records
kifu_publish wdoor --records-dir ~/floodgate/records --archive-dir "$SHOGI_DATA/floodgate-archive"
```

1. `--records-dir` 直下の `*.csa` から `$EVENT:` 行を読み、wdoor の対局 ID
   （`wdoor+<ゲーム名>+<先手>+<後手>+<開始時刻 14 桁>`）を集めます。サブディレクトリは見ません。
   拡張子の直前が `_reconnect_fragment`のファイルと、`$EVENT:` が wdoor の ID でないファイル（他サーバーでの
   対局）は対象外です。読めないファイルは警告を出して飛ばします。
   棋譜のほかの行が Shift_JIS でも、`$EVENT:` の対局 ID が ASCII なら取り出せます。ID 自体に Shift_JIS の日本語が含まれる場合は、文字化けを防ぐため、あらかじめ棋譜を UTF-8 に変換してください。
2. ID の重複を除いて昇順に並べ、1 局ずつ `POST {api-base}/admin/games/import-wdoor` を送ります。
   サーバーに保存済みの局は wdoor へ取りに行かず `exists` になるので、同じディレクトリに対して
   何度でも実行できます。
3. サーバーが「wdoor に棋譜が無い」と返した局は、`--archive-dir` があればその配下の
   wdoor 版 CSA を `POST {api-base}/admin/games/upload` に `source: "wdoor"` で送ります。探す場所は
   `<archive-dir>/YYYY/MM/DD/<id>.csa`、次に `<archive-dir>/<id>.csa` です。ファイルの `$EVENT:` が
   対局 ID と一致しないとき、UTF-8 でないときは送らずに失敗とします。`--archive-dir` が無い、
   またはファイルが見つからない局も失敗になります。

「wdoor に棋譜が無い」と判定するのは、HTTP 404 で、応答本文の前後の空白や改行を除くと
`Not Found on wdoor` になるときだけです
（サーバーの `kifu_import_api` が返す本文）。それ以外の 404 は API の場所が違う（`--api-base` が
`/api/v1` までを指していない、取り込み API が未デプロイ）ので、アーカイブへは切り替えず、
`--api-base` の確認を促すメッセージで失敗にします。

手元の `.csa`（`csa_client` の出力）は ID を集めるためだけに使い、本文は送りません。公開されるのは
両対局者の評価値・読み筋を含む wdoor 版の棋譜です。

`--dry-run` では集めた対局 ID を 1 行 1 件で出します。

## `jsonl` で JSONL を CSA に変換して送る

```bash
# 1 局だけ
kifu_publish jsonl --input runs/sprt/pair-0-1__base-vs-test.jsonl --event SPRT-2026-10 --game-id 12
# ファイル内の終局した全局
kifu_publish jsonl --input ~/floodgate/records/jsonl/20261009_000001_RAMU_vs_Panda.jsonl --event local
# 送らずに変換結果だけ確認（標準出力へは 1 局分。複数局は --out-dir に書く）
kifu_publish jsonl --input game.jsonl --event test --game-id 1 --dry-run > game.csa
kifu_publish jsonl --input game.jsonl --event test --dry-run --out-dir ./csa-out
```

複数局を確認するときは、書き出し先の同名ファイルが上書きされます。入力名から取り除くのは最後の拡張子だけです。たとえば `game.jsonl.gz` の対局 12 は `game.jsonl-12.csa` になります。

`meta` / `move` / `result` 行から、対局ごとに次の内容の CSA を作り、
`POST {api-base}/admin/games/upload` に `source: "upload"` で送ります。入力は 1 行ずつ読み、
`result` 行が現れた局から順に変換して送ります。メモリに持つのは `result` 行がまだ来ていない局の
move 行で、`tournament` のように 1 局分をまとめて書くファイルなら 1 局分です。

- 対局者名: `move` 行の `engine`（先手・後手それぞれ最初の手）。片方が 1 手も指していない局は、
  `csa_client` の JSONL なら相手側の `engine_cmd.path_*`（`remote:<名前>`）か `result.winner` から
  生の名前を取り、どちらも使えなければ `meta.engine_cmd` の 2 つのラベルのうち指した側でない方を使います
  （`csa_client` のラベルはファイル名用に `.` などを `_` に置き換えた名前）。
- 開始局面: 最初の手の `sfen_before` です。平手以外（定跡の途中から始める SPRT、駒落ち、後手番開始）も
  そのまま開始局面として書きます。
- 指し手・消費時間: `move_usi` を CSA の指し手に直し、`elapsed_ms` を秒に切り捨てて `T<秒>` に書きます。
  終局用の擬似指し手（`resign` / `win` / `timeout` / `illegal` / `none`）と、時間切れで盤面に
  反映されなかった手は指し手行にしません。`tournament` の反則手は、元の手（`raw_move_usi`）を
  CSA に直せれば `'ILLEGAL_MOVE(<手>)` コメントとして残します。
- 評価値・読み筋: `eval.score_cp`（詰みは `score_mate` の符号で ±100000）を評価値に換算し、
  `eval.pv` を CSA の指し手列にして `'** <評価値> <読み筋>` に書きます。読み筋の先頭は実際の指し手
  そのもの（`csa_client` が Floodgate へ送るコメントと同じ。wdoor の棋譜には、相手の応手から
  始める流儀のエンジンも混在する）。先頭が実際の指し手と違う読み筋は書かず、評価値だけ残します。
  途中に USI として読めない手・局面に適用できない手があれば、その手の前までを書きます。
- 開始・終了時刻: `$START_TIME` は `meta.timestamp`（`tournament` では実行開始時刻）を JST に
  直した時刻です。サーバーは CSA の時刻を JST として読みます。`'$END_TIME:` は開始時刻 + 消費時間の合計です
  （時間切れになった手など、指し手行にしない終局時の手の時間も含む）。
- `meta.settings` の持ち時間（`btime`）、秒読み（`byoyomi`）、加算時間（`binc`）はミリ秒単位です。
  すべて 0 なら持ち時間の行を省きます。それ以外は持ち時間を分単位、秒読みを秒単位で切り捨て、
  `$TIME_LIMIT:HH:MM+SS` に書きます。加算時間は秒未満を切り捨て、1 秒以上の場合だけ
  `'Increment:<秒>` を書きます。

出力の書式は [CSA の書式](#csa-の書式)のとおりです。同じ入力・同じ `--event` からは常に同じ CSA が
でき、サーバーの棋譜 ID は本文から決まるので、送り直しても重複しません（`exists` になる）。
`--event` は本文の `$EVENT:` に入るため、**`--event` を変えて送り直すと別の棋譜 ID になり、
同じ対局が重複して登録されます**。

### 終局理由の対応

JSONL の `result.reason` を CSA の終局行に直します。

| `reason` | 終局コマンド | `'summary:` の理由 |
|---|---|---|
| `resign` | `%TORYO` | `toryo` |
| `timeout`（tournament）/ `time_up`（csa_client） | `%TIME_UP` | `time up` |
| `illegal_move` | なし（反則手が分かれば `'ILLEGAL_MOVE(<手>)`） | `illegal move` |
| `win`（tournament、宣言の move 行あり）/ `win_declaration`（csa_client） | `%KACHI` | `kachi` |
| `sennichite_perpetual_check`（tournament）/ `oute_sennichite`（csa_client） | なし | `oute_sennichite` |
| `sennichite` | `%SENNICHITE` | `sennichite` |
| `jishogi` | `%JISHOGI` | `jishogi` |
| `max_moves` | `%MAX_MOVES` | `max_moves` |
| `abnormal` | `%CHUDAN` | `abnormal` |
| `adjudication_resign` / `adjudication_win`（tournament の評価値による裁定） | `%TORYO` | `toryo` |
| `win` / `lose`（csa_client、サーバーが理由行を送らなかった決着） | `%TORYO` | `toryo` |

変換できた対局には必ず `'summary:` 行があり、勝敗はその行が持ちます。次の対局は変換せず、その局を
失敗として数えます。

- 勝敗が確定していない局: 勝者がなく（`outcome` が `draw`）、理由が引き分け（`sennichite` /
  `jishogi` / `max_moves`）でもないもの。`csa_client` が自分の投了・入玉宣言の後にサーバーの
  結果を受け取れず切断した局（`reason` は `resign` / `win_declaration`）がこれに当たります。
- `error` の付いた不成立局、`adjudication_draw`・`no_bestmove`・`interrupted` など上の表にない理由。
- 指し手が 1 手もない局、指し手を局面に適用できない局。

JSONL の `interrupted`・`censored` は未終局なので変換しません。旧形式の CSA ログでも同じ未決理由は拒否します。旧形式の `draw` と `max_moves` の組は引き分けと区別できないので引き分けに変換します。

## `csa` で CSA を正規化して送る

```bash
# 1 ファイル
kifu_publish csa --input wcsc36-final.csa --event WCSC36
# ディレクトリ（大会の公式アーカイブを展開したもの）
kifu_publish csa --input wcsc35_kifu/ --event WCSC35
kifu_publish csa --input wcsc31_kifu/ --event WCSC31 --fallback-start-time "2021/05/03 09:00:00"
# 送らずに確認（1 ファイルは標準出力、ディレクトリは --out-dir に書く）
kifu_publish csa --input wcsc35_kifu/ --event WCSC35 --dry-run --out-dir ./csa-out
```

文字コードは UTF-8 として読めなければ Shift_JIS（CP932）として読み、UTF-8 で送ります。どちらでも
ないファイルは失敗になります。1 件の失敗では止めず、最後に件数を出します。

CP932 として読むのは割り当ての確かな文字だけで、次のものを含むファイルは読み取り失敗にします
（文字化けした対局者名を登録しないための意図的な制限）。

- 1 バイトの `0x80` / `0xA0` / `0xFD`〜`0xFF`（CP932 に割り当てが無い）。
- 外字（第 1 バイト `0xF0`〜`0xF9`。Unicode の私用領域 U+E000〜U+F8FF に写るだけで、作成者の
  環境の外字フォントが無いと何の文字か分からない）。
- 対応表に無い 2 バイトの組。

送る前に、サーバーが読める形へ次の正規化をします（WCSC31〜35・WCSO1 の公式アーカイブで見つかった
書式のゆれが対象。サーバーが元々読める棋譜は内容を変えない）。改行は LF にそろえ、行末の空白は
落とします。

サーバーの棋譜 ID は本文の SHA-256 から決まります。`$START_TIME` がある棋譜の正規化結果は
そのファイルの内容だけで決まるので、送り直しても重複しません（正規化済みの CSA をもう一度通しても
変わらない）。**`$START_TIME` を補完した棋譜の本文（= 棋譜 ID）は、投入単位に依存します**（下記）。

持ち時間は、サーバーが読める形式の `$TIME_LIMIT:` が棋譜にない場合に限り、最初に変換できる行だけを使って補います。

| 入力 | 出力 |
|---|---|
| 棋譜の先頭にある `'CSA encoding=` で始まる行（例 `'CSA encoding=SHIFT_JIS`、`'CSA encoding=UTF-8`） | UTF-8 で送るため、宣言された文字コードにかかわらず削除する |
| 指し手・`%` 行の後ろに単独である `T<秒>`（WCSC31 / 32・WCSO1） | 直前の指し手・`%` 行に `,T<秒>` として連結（間のコメント行・空行は飛び越える。`+7776FU,'memo` のようなインラインコメントつきの行は `+7776FU,T3,'memo` にする） |
| `$TIME:900+0+5`（CSA V3.0 の総秒 + 秒読み + 加算。WCSC35） | 元の行の次に `$TIME_LIMIT:00:15+00` と `'Increment:5` を足す |
| `$TIME_LIMIT:15分＋手番×5秒`（WCSC33）/ `'$TIME_LIMIT:15分＋手番×5秒`（WCSC34）。どちらも全角の `＋` の代わりに半角の `+` も使用可 | 元の行はコメントにして残し、`$TIME_LIMIT:00:15+00` と `'Increment:5` を足す |
| `$START_TIME` が無い | 局面（`PI` / `P1`）の直前に `$START_TIME:` とその由来のコメント行を足す（下記） |

- 持ち時間は、上の書式以外（総秒が 60 で割り切れない `$TIME:` など）には触りません。持ち時間の
  記載が無い棋譜に推測で足すこともしません（その対局は持ち時間なしで登録される）。
- サーバーは `$START_TIME` の無い棋譜を受け付けません。開始時刻が無い棋譜には、同じディレクトリの同じ回戦の棋譜から、
  `YYYY/MM/DD HH:MM:SS` 形式（各桁数固定）の `$START_TIME` のうち最も早い時刻を入れます。
  拡張子を除いたファイル名を `_` で区切って 3 要素以上ある場合に、先頭 2 要素で大会と回戦を識別します。
  例えば `WCSC31_L8_AUA_ABZ.csa` なら `WCSC31_L8` を使います。`WCSC31_L8.csa` では回戦を判定できません。
  同じ回戦から補えない場合は `--fallback-start-time` の値を入れます。
  どちらも無い棋譜は送らず、`skipped <ファイル>: 開始時刻なし` として `excluded` に数えます。
  足した行の次には、由来を示すコメント行（`'開始時刻は記録が無いため…`）が入ります。
- **補完した開始時刻や補完方法が変わると、別の棋譜 ID で重複して登録されます。**
  同じ回戦の棋譜が増減すると、最も早い開始時刻が変わることがあります。
  1 ファイルだけを指定すると他の棋譜を参照できないため、`--fallback-start-time` の値が必要です。
  補完した時刻が同じでも、同じ回戦から補った場合と `--fallback-start-time` を使った場合では、
  棋譜 ID の生成に使う CSA 本文に入る由来のコメントが異なります。
  **再投入は必ず同じディレクトリ単位・同じ `--fallback-start-time` で行ってください。**
  補完した棋譜は、ファイルごとに採用した時刻と方法を標準エラーに出します
  （`start-time <入力ディレクトリからの相対パス>: <時刻> (同じ回戦の最も早い開始時刻 | --fallback-start-time)`、
  最後に `filled_start_time=<件数>`）。
- 局面より後ろの単独の `T<秒>` 行に連結先が無い（直前の指し手・`%` 行に既に時間が付いている、
  指し手がまだ無い）棋譜は、消費時間を落とさずに変換失敗
  （`failed[消費時間の行を指し手に連結できない]`）にします。
- 行末空白・CRLF・BOM のある UTF-8 の CSA は、行末空白と BOM を除いて LF にそろえます。正規化せずに登録済みの本文と異なる場合は別の棋譜 ID になります。
- `V3.0`、`$MAX_MOVES` / `$JISHOGI` / `$SITE`、盤面の `P1`〜`P9`、`'** <評価値> <読み筋>` など、
  それ以外の行はそのまま送ります。

送信する CSA 本文は UTF-8 で 1 局あたり 512 KiB 以下にしてください。上限を超えるとサーバーは HTTP 413 を返します。
サーバーは指し手を初期局面から再生できない棋譜を受け付けません（HTTP 422、その局は `failed`）。
最後の指し手が反則手の場合は、`'summary:` 行がなく、最後の終局コマンドが `%ILLEGAL_MOVE` の棋譜だけを受け付けます。

## `kif` で電竜戦の KIF を CSA に変換して送る

```bash
kifu_publish kif --input kifu_dr6production/ --event 電竜戦6
kifu_publish kif --input game.kif --event 電竜戦6 --dry-run > game.csa
kifu_publish kif --input kifu_dr6production/ --event 電竜戦6 --dry-run --out-dir ./csa-out
```

電竜戦の公式 KIF（第 2〜6 回の本戦アーカイブで確認した形式。文字コードは `csa` と同じく
UTF-8 でなければ Shift_JIS として読む）を CSA に変換し、`csa` と同じく
`POST {api-base}/admin/games/upload` に `source: "upload"` で送ります。移動元が括弧で書かれている
（`７六歩(77)`）ので盤面を追わずに変換します。合法性はサーバーが取り込み時に確かめます。

```text
V2.2
N+<先手>
N-<後手>
$EVENT:<棋戦>
$START_TIME:<開始日時>
$TIME_LIMIT:00:10+00
'Increment:2
'先手持ち時間420秒削減
'指定局面名：先手3分
PI
+
+5958OU,T3
'** 122 -5251OU +4859OU -3334FU
...
%TORYO,T0
'まで84手で後手の勝ち
```

- ヘッダ: `先手：` / `後手：`（末尾の空白・タブは落とす）、`棋戦：`、`開始日時：`。
  `*時間設定：10分-1手2秒加算` は `$TIME_LIMIT:00:10+00` と `'Increment:2` にします（この書式以外は
  持ち時間を書かない）。`*先手持ち時間…秒削減` / `*後手持ち時間…秒削減` と `*指定局面名：…` は
  コメントとして残します。それ以外の `*` 行（順位・勝敗・戦型タグなど）は落とします。
- 開始局面は平手を既定とし、KIF の局面図があれば盤面・持駒・手番を CSA に移します。
- 指し手: `同` は直前の移動先、`打` は移動元 `00` です。CSA には移動後の駒種を書きます（`３三角成(88)` →
  `8833UM`、`２二成香(32)` → `3222NY`）。消費時間 `( m:ss/…)` は `,T<秒>` に変換します。
  終局の手（`投了` など）の消費時間も `%TORYO,T<秒>` のように終局コマンドに付けて残します
  （時間の欄が無い終局の手には付けません。宣言の行が 2 行続く棋譜では最初の行の時間）。
  `$END_TIME` の無い棋譜では、サーバーは終了時刻を「開始時刻 + 指し手と終局の行の消費時間の
  合計」として導出します。
- 評価値: `**対局 評価値 <数値> 読み筋 <手…>` は、直前の指し手の次の行に
  `'** <数値> <CSA の読み筋>` として書きます（数値は KIF に書かれた値のまま）。読み筋は
  変換できない手が出たところで切ります。数値でない評価値はコメントごと落とします。
- 元の `まで…` 行は末尾にコメントとして残します。

### 終局表記の対応

| KIF の最後の手 | 終局コマンド |
|---|---|
| `投了` | `%TORYO` |
| `千日手` | `%SENNICHITE` |
| `切れ負け` | `%TIME_UP` |
| `入玉宣言` / `入玉勝ち` | `%KACHI`（宣言した側 = その手番の勝ち） |
| `持将棋` | `%JISHOGI`（`*終局理由：最大手数` なら `%MAX_MOVES`） |
| `反則負け`（非合法手・王手千日手） | `まで` 行の勝者の反対側の `%+ILLEGAL_ACTION` / `%-ILLEGAL_ACTION` |
| 終局の手も `まで` 行も無い（`*終局理由：接続切れ` で指し手だけ、など） | `%CHUDAN` |

`中断` / `詰み` など、表に無い終局表記の棋譜は変換せず `failed[未対応の終局表記]` になります。
同じ宣言の行が 2 行続く形（`入玉宣言` / `入玉勝ち`。電竜戦の棋譜はこの形）は 1 回の宣言として読みます。

次の棋譜は送りません。

- `excluded`（対象外）: 指し手が 1 つも無い（`指し手なし`）、`手合割` が平手でない（`平手以外`）、
  `開始日時` が無い・読めない（`開始時刻なし`）。
- `failed`（変換失敗）:
  - 開始局面の局面図を変換できません。
  - 変換できない指し手、手数が連続していない、上の表に無い終局表記。
  - 終局の手の後に指し手や別の終局表記、変化手順などの行が続きます（`終局の手の後に指し手が続く`。
    どこまでが対局か決められないので、最初の終局で切って送ることはしません。`まで` 行・空行・
    `*` で始まるコメント行は続いてよい）。
  - `反則負け` なのに `まで` 行から勝者が読めません。
  - `まで…先手の勝ち / 後手の勝ち / 引分け` と変換結果（サーバーが終局コマンドと手番から決める
    勝敗）が食い違います。終局の手が無いのに `まで` 行がある棋譜もこれに含めます（`%CHUDAN` で送ると
    記録された結果が消えるため）。
  - `まで N手で…` の N が指し手の数と合いません（`手数が まで 行と合わない`）。N は終局の手を
    除いた指し手の数です。入玉の宣言だけは宣言の行も 1 手に数えます（317 手指して 318 手目に宣言なら
    `まで318手`）。

## `event` で大会情報を登録する

```bash
kifu_publish event --event WCSC35 \
    --title "第35回世界コンピュータ将棋選手権" \
    --organizer "コンピュータ将棋協会" \
    --official-url https://example.org/wcsc35/ \
    --kifu-source-url https://example.org/wcsc35/kifu/ \
    --terms-note "棋譜の利用条件の要約"
```

`PUT {api-base}/admin/events/{event}` を送ります。`GET {api-base}/games/events` の該当イベントに
`meta` として付き、ビューアが大会名や公式リンクの表示に使います。棋譜を 1 局も送っていない
イベントにも登録できます。同じイベントへの再実行は全体の置き換えで、省略した任意項目は未登録に戻ります。
入力の検証（文字数、制御文字、URL の形）はサーバーが行い、不正なら HTTP 400 で失敗します。

本文に知らない項目があるとサーバーは 400 を返します（全体の置き換えなので、項目名の誤りを黙って
捨てない）。

`--dry-run` では送る JSON を標準出力に、`PUT admin/events/{event}` を標準エラー出力に出します。成功時は `updated <event>` を出します（件数の行は出さない）。

## 出力と終了コード

棋譜の送信では 1 局ごとに結果を出し、最後に件数を出します。失敗した局は標準エラーに記録して次の局へ進みます。

```text
created wdoor-20261009000001-0123456789 wdoor+floodgate-300-10F+RAMU+Panda+20261009000001
exists  wdoor-20261009003000-abcdef0123 wdoor+floodgate-300-10F+RAMU+Other+20261009003000
failed  wdoor+floodgate-300-10F+Old+RAMU_TF+20260706123000: wdoor に棋譜がなく、... にも見つかりません
created=1 skipped=1 excluded=0 failed=1
```

| 表示 | 意味 |
|---|---|
| `created` | 新しく保存された |
| `exists`（件数は `skipped`） | サーバーに保存済みで何もしなかった（応答の `created` が `false`） |
| `skipped <ファイル>: <理由>`（件数は `excluded`） | 送る前に対象外にした（`csa` / `kif` の開始時刻なし・指し手なし・平手以外） |
| `failed` | 送信・変換に失敗した（HTTP ステータスと応答本文の先頭を表示） |

`--dry-run` では件数と失敗の記録を標準エラー出力に分けます。標準出力には対局 ID または CSA だけが残ります。

`csa` / `kif` は、件数の行の前に、読んだ文字コードごとのファイル数、変換できた局数、
送らなかった理由ごとの件数を標準エラーに出します。
ディレクトリを `--dry-run` で `--out-dir` なしに通すと、CSA は出さずに 1 局ごとの
`ok <ファイル>` とこの集計だけを標準エラー出力に出します。

```text
decoded[utf-8]=78
decoded[cp932]=220
converted=296
excluded[指し手なし]=1
failed[手数が連続していない]=1
```

`--dry-run --out-dir <DIR>` で書き出した CSA は、サーバーの取り込みと同じ検証（全手の合法性、
結果の導出。KIF から変換したものは `まで` 行の勝敗との一致も）にまとめて通せます。大会の
アーカイブを送る前の確認に使います。

```bash
KIFU_VERIFY_DIR="$PWD/csa-out" cargo test -p rshogi-csa-server-workers \
    --test integration kifu_archive_import:: -- --ignored --nocapture
```

### うまくいかないとき

- 終了コードは失敗が 0 件なら 0、1 件でもあれば 1 です。環境変数や実行時に検査する値の不備、入力を開けないなどの実行エラーも 1 です。必須引数の不足など、コマンドラインの解析エラーは 2 です。
- JSONL の行を読めない、JSON が壊れている、対象の `result` より前に `meta` が無いといった場合は途中で終了します。対象の終局済み対局が無いときは `--game-id` と入力を確認してください。
- CSA・KIF の該当ファイルが 0 件の場合や、変換結果をファイルに書き出せない場合も処理が止まります。

## CSA の書式

`jsonl` が作る CSA と `csa_client` が保存する CSA は、wdoor の公開棋譜と同じ並びにそろえています。

```text
V2.2
N+<先手名>
N-<後手名>
$EVENT:<イベント>
$START_TIME:2026/10/09 12:00:00
$TIME_LIMIT:00:05+00
'Increment:10
P1-KY-KE-GI-KI-OU-KI-GI-KE-KY
...
+
+7776FU
T2
'** 54 +7776FU -3334FU +2726FU
-3334FU
T0
'** 30 -3334FU +2726FU
%TORYO
'summary:toryo:<先手名> lose:<後手名> win
'$END_TIME:2026/10/09 12:01:04
```

- 時刻は JST です。`$TIME_LIMIT:HH:MM+SS` は持ち時間の時:分と秒読みの秒で、フィッシャーの加算は
  wdoor と同じ `'Increment:<秒>` コメントに書きます（上の例は 5 分 + 1 手 10 秒加算）。
- `'** <評価値> <読み筋>` は直前の指し手のコメントです。評価値のない手には書きません。
- `'summary:<理由>:<先手名> <win|lose|draw>:<後手名> <win|lose|draw>` が勝敗を持ちます。勝敗が
  決まっている局には必ず書きます。
- 反則負け（`illegal move`）と連続王手の千日手（`oute_sennichite`）は、wdoor の実物と同じく
  `%` コマンドを書かずに `'summary:` で終えます。反則手は指し手行にせず、分かる場合は
  `'ILLEGAL_MOVE(<手>)` コメントにします。異常終了（`abnormal`）の終局コマンドは `%CHUDAN`
  （wdoor の実物は末尾が `%TORYO` のこともある。どちらも勝敗は `'summary:` で決まる）。
- `'summary:` の理由は、wdoor の実棋譜（2026 年 6〜7 月の約 2.4 万局）に現れる 9 種
  （`toryo` / `time up` / `sennichite` / `kachi` / `abnormal` / `illegal move` /
  `oute_sennichite` / `max_moves` / `oute_kaihimore`）の表記に合わせています。
  `oute_kaihimore`（王手放置）は CSA プロトコル上 `#ILLEGAL_MOVE` として届き区別できないので、
  このツールと `csa_client` は `illegal move` と書きます。`jishogi`（`#JISHOGI` + `#DRAW` の持将棋
  引き分け）は wdoor にない独自のラベルです。

`kifu_player` / `book_from_csa` などリポジトリ内の CSA の読み手は、`'summary:` 行があれば
終局コマンドより優先して勝敗を決めます。
