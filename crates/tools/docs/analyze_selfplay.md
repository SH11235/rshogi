# analyze_selfplay

`tournament` などが出力した対局ログ（JSONL）を読み、エンジンごとの勝敗、直接対決、Elo / nElo、NPS や探索の深さなどの統計を表示します。SPRT の事後判定、開始局面別の集計、評価値の一致による裁定の後付け集計もできます。

## クイックスタート

```bash
# 勝敗と統計を表示する（ファイルか run ディレクトリを指定）
./target/release/analyze_selfplay runs/selfplay/{DIR}/*.jsonl

# SPRT の判定も表示する
./target/release/analyze_selfplay --sprt runs/selfplay/{DIR}/*.jsonl

# 機械で読む JSON で出力する
./target/release/analyze_selfplay --json runs/selfplay/{DIR}/*.jsonl
```

- ディレクトリを渡すと、直下の JSONL をパス順に読みます。`control_history.jsonl` と `engine_init.jsonl` は対局ログとして読みません。
- 対局ログと同じディレクトリにある `meta.json` で、実行が正常に終わったかを確かめます。JSONL だけを別の場所へコピーすると実行の状態を確認できないので、`meta.json` も一緒に残してください。
- 入力が不完全だと終了コードは非ゼロになります。詳しくは [不完全な入力と部分集計](#不完全な入力と部分集計) を参照してください。

## オプション

### 基本

| オプション | デフォルト | 説明 |
|---|---|---|
| `FILES...` | 必須 | 集計する JSONL ファイルまたは run ディレクトリ（複数可） |
| `--json` | off | 結果を JSON で標準出力に出す |
| `--allow-partial` | off | 不完全な入力でも、部分集計を出して成功で終わる。SPRT の採否は invalid のまま |
| `--by-startpos` | off | [開始局面別の集計](#開始局面別の集計) を追加する |

### SPRT の事後判定のオプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--sprt` | off | [SPRT の事後判定](#sprt-の事後判定) を表示する |
| `--sprt-test-label LABEL` | meta から推定 | 検定する側（H1、test）のラベル |
| `--sprt-base-label LABEL` | meta から推定 | 基準の側（H0、base）のラベル |
| `--sprt-nelo0 X` | meta、なければ 0 | H0 の nElo |
| `--sprt-nelo1 X` | meta、なければ 5 | H1 の nElo。nelo0 < nelo1 が必要 |
| `--sprt-alpha X` | meta、なければ 0.05 | 第一種過誤率 α |
| `--sprt-beta X` | meta、なければ 0.05 | 第二種過誤率 β |

### 裁定の後付け集計のオプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--adjudication-sweep` | off | [評価値の一致による裁定の後付け集計](#評価値の一致による裁定の後付け集計) を行う。通常の集計はしない |
| `--sweep-scores LIST` | `500,600,700,800,900,1000` | 後付け集計で試す閾値 X（cp、カンマ区切り） |
| `--sweep-movecounts LIST` | `2,3,4,6,8` | 後付け集計で試す各側の連続手数 N（カンマ区切り） |

nElo の負の値は `--sprt-nelo0 -20 --sprt-nelo1 -5` のように、スペースで区切ってそのまま渡せます。

GUI やスクリプト向けのオプション（`--describe-json` など）は [ほかのプログラムから呼ぶ](#ほかのプログラムから呼ぶ) を参照してください。

## 表示の読み方

### 表示の視点

- エンジンの `A(...)`、`B(...)` のラベルは、エンジン ID の辞書順で決まります。
- 直接対決の勝率と Elo / nElo の符号は、辞書順で左側のエンジンから見た値です。
- `--sprt` を付けると、検定する組を `test vs base` の順に表示し、直接対決も SPRT のレポートも test から見た値にそろえます。
- JSON の `head_to_head` は常に辞書順です。SPRT の `test`・`base` と統計値は test から見た値です。

### 対局の組と除外する対局

nElo と SPRT の五項分布（pentanomial）の集計では、同じ開始局面で先後を入れ替えた 2 局を 1 組（ペア）として扱います。

- `pair_index` と `attempt` が同じ 2 局だけを組にします。`attempt` の無い古いログは 0 として扱います。
- エラーの局を含む組は、正常に終わったもう一方の局も含めて、勝敗・直接対決・SPRT の集計から除きます。
- 片方しか終わっていない組も除き、その件数を表示します。

追加の統計として `error局`、`errorペア`、`再試行ペア`、`枯渇ペア` を表示します。`枯渇ペア` が 1 以上なら計算環境の障害とみなし、その検定は無効（invalid）になります。

### 先後別の勝率

先手・後手の「決着局勝率」は、引き分けを分母に含めません。括弧内も「勝数 / 決着局数」で、全局数は別に表示します。

- 例: 1 勝 1 分なら `100.0%（1/1 決着局、全 2 局）` です。得点率（(勝数 + 0.5 × 引分数) / 全局数）とは違います。
- 全局が引き分けのときと 0 局のときは、勝率を `-` と表示します。
- 先後の情報が無い summary を含む組では、先後別の集計を「不明」と表示します。

### 終局理由

「終局理由」の表には、`reason` ごとの件数と、入力の全 result 行に対する割合を表示します。終局の様子を見るための表なので、エラーの局・再試行前の局・重複した行・組になっていない局も 1 件ずつ数えます。勝敗や SPRT で除く対局の条件は変わりません。

- 表示の順は `resign`、`win`、`sennichite`、`sennichite_perpetual_check`、`adjudication_resign`、`adjudication_win`、`adjudication_draw`、`max_moves`、`timeout`、`illegal_move`、`no_bestmove`、`error` で、その後に他の理由を辞書順に並べます。0 件の理由は表示しません。
- `max_moves 到達率` は 0 件でも別の行に表示します。
- `error` で始まる理由は `error` にまとめ、理由の無い古いログは `unknown` とします。
- result 行が 1 つも無い入力では、この節を表示しません。
- `--json` では `extra.reasons` に `{ "理由": 件数 }` を出します。

勝敗の数え方は次のとおりです。

| 終局理由 | 扱い |
|---|---|
| `sennichite`、`adjudication_draw`、`max_moves` | 引き分け |
| `sennichite_perpetual_check`、`adjudication_resign`、`adjudication_win` | 勝者の勝ち |

## SPRT の事後判定

`--sprt` を付けると、集計した対局から SPRT の判定を計算して表示します。

- test と base のラベルを省くと、meta の SPRT 情報、`base_label` の記録、ラベル名（`base` を含むかなど）の順に推定し、推定の根拠を標準エラー出力に表示します。
- nElo・α・β は、コマンドラインの指定、meta の値、既定値（nelo0=0、nelo1=5、α=0.05、β=0.05）の順に決まります。

### 停止時点の判定と最終の判定

tournament の SPRT の採否は、最初に境界に達した時点の判定で決まります。入力が 1 回の tournament の実行だけで、その `meta.json` に `sprt_stopped_at`（境界に達した時点の集計）があれば、SPRT のレポートと JSON の `sprt.stopped_at` に表示します。

`decision` は、停止の後に回収した組も含めた最終の集計による判定です。停止時点の判定と食い違うときは、標準エラー出力に警告を出します。

次の場合は停止時点の判定を表示しません。

- 複数の実行を合算したとき
- ラベルや nElo・α・β を停止時と変えて解析したとき
- 無効（invalid）な実行のとき

### 他の実装と LLR を比べるとき

この SPRT は、五項分布のうち 0 件の区分に 0.001 件を補ってから正規化します。確率そのものに下限を置く実装とは、LLR や採否が変わることがあります。比べるときは、同じ仮説・同じ組・同じ停止時点で比べてください。手順は [LLR の計算と保存ログの再計算](tournament.md#llr-の計算と保存ログの再計算) を参照してください。

## 不完全な入力と部分集計

次のどれかに当てはまると、結果を部分集計として扱います。

- 指定したファイルが無い、壊れている、または有効なデータが無い
- 片方しか終わっていない組がある
- SPRT の集計に失敗した
- 同じディレクトリの `meta.json` が、未完了または無効を示している

部分集計では、JSON の `extra.invalid` が `true` になり、`extra.input_issues` に理由を出します。`sprt.decision` は invalid（採否なし）です。終了コードは非ゼロになります。`--allow-partial` を付けると部分集計を出して成功で終わりますが、正式な採否にはなりません。どの入力にも有効な対局データが無いときは、集計をせずに止まります。

### 集計するものが無いとき

- 通常の集計で、読み込めて、両エンジンの名前と正の予定局数を持つファイルが 1 つも無いと、`--json` の標準出力は `null` になり、終了コードは非ゼロです。通常の対局ログは、これらを持つ `meta` 行だけでも、完了 0 局の組として集計します。
- `--adjudication-sweep` で、どの条件でも集計局数が 0 のときは、`--json` の標準出力は `[]` になり、終了コードは非ゼロです。

### meta.json による判定

`meta.json` が次のどれかなら、入力は不完全です。

- `run_status` が `running`、`interrupted`、`worker_failed`、または未知の値
- `invalid` が `true`
- `incomplete_pairs` か `unreturned_games` が 1 以上

`meta.json` が無い古いログはそのまま集計します。`meta.json` があるのに読めない、または壊れているときは、古いログとしては扱いません。上の項目を持たない古い形式の `meta.json` は、この検査だけでは無効にしません。

SPRT が境界に達したときや、実行中に目標の局数を変えたときは、予定より少ない局数で正常に終わります。そのため、起動時の `settings.games` に届いていないことだけでは無効にしません。完成した組だけが残った中断は `run_status` で見分けます。

### 勝者の記録が無い古いログ

`winner` の無い古い形式では、slot 0 を meta の先後、slot 1 をその逆として、通常の勝敗と五項分布の勝者を同じ規則で決めます。`winner` があればそちらを使います。

## 開始局面別の集計

```bash
./target/release/analyze_selfplay --by-startpos /path/to/run-a /path/to/run-b
./target/release/analyze_selfplay --by-startpos --json /path/to/run-a
```

通常の集計の後に、開始局面ごとの表を出します。別のマシンや別の実行でも、開始局面の文字列が同じなら合算します。

- 開始局面は result 行の `startpos` を優先して使い、無ければ同じディレクトリの `meta.json` にある `start_positions[startpos_idx]` を使います。result 行に `startpos` があれば、meta が無くても集計できます。
- 表の番号は開始局面の文字列の辞書順で振り、番号と局面の対応も表示します。
- `startpos_name` があれば、局面の表示と JSON の行に名前を添えます。同じ局面に名前が複数あれば、辞書順にカンマで区切ります。

表の列は次のとおりです。

| 列 | 内容 |
|---|---|
| 対局数・先手勝ち・後手勝ち・引き分け | 先手・後手は盤上の手番（outcome の black / white）で数える |
| 先手得点率 | (先手勝ち + 0.5 × 引き分け) / 対局数 |
| 終局理由 | 採用した対局だけの件数（通常の終局理由の表は全 result 行） |
| 平均手数 | `plies` の平均 |
| 平均所要秒数 | 1 局の move 行の `elapsed_ms` の合計の平均。時間切れの move 行も含める |
| 10・20・40 手の手順数 | 開始局面からその手数までの、異なる手順の数と集計した局数 |

- 平手から偶数手進めた開始局面では、最後の 1 手（候補手）を指したのは後手です。
- 手順数の列では、その手数まで進まなかった局と、開始局面から途切れずに続く指し手のログが無い局を数えません。時間切れで指されなかった手は手順に入れません。
- 対局の採否は通常の集計と同じです。エラーを含む組・重複・組になっていない局を除き、正常に再試行した局を採ります。
- 開始局面を特定できない局は、この表からだけ除き、件数を表と標準エラー出力の警告に示します。result 行に `startpos` が無く、さらに meta.json が読めない、開始局面の一覧が無い、`startpos_idx` が無いか範囲外、のどれかに当てはまる局です。summary だけの入力も開始局面が無いので除外に数えます。
- メモリは、開始局面ごとの異なる先頭手順の数に応じて増えます。move 行は全件を保持せず、局ごとに先頭 40 手までを保持します。
- 同じ手を表す表記の違い（`pass` と `0000` など）は同じ手として数えます。

`--json` ではトップレベルの `by_startpos` に `excluded_games` と `rows` を追加します。各行は `startpos`、`games`、`black_wins`、`white_wins`、`draws`、`black_score_rate`（0〜1）、`reasons`、`average_plies`、`average_seconds`、`prefixes` を持ちます。`prefixes` は `{ "plies": 10, "unique": 3, "games": 8 }` の形で、10・20・40 手の順に並びます。`--by-startpos` を付けなければ `by_startpos` は出しません。

## 評価値の一致による裁定の後付け集計

`--adjudication-sweep` は、両側の評価値の一致による裁定（tournament と `spsa --dispatch async` の `--adjudicate-agreement "movecount=N,score=X"`）を、記録済みの対局に当てはめて、X と N の組ごとに集計します。裁定の閾値を決める前の確認に使います。通常の勝敗の集計はしません。

```bash
./target/release/analyze_selfplay --adjudication-sweep \
  --sweep-scores 500,600,700,800,900,1000 --sweep-movecounts 2,3,4,6,8 \
  runs/selfplay/{DIR}/*.jsonl
```

| 列 | 意味 |
|---|---|
| `games` | 集計した局（エラーの局と未決の局を除く） |
| `adjudged` | 裁定が出た局の割合 |
| `mismatch` | 裁定した局のうち、実際の結果と食い違う局（`reversed` + `drawn`）の割合 |
| `reversed` | 裁定した勝者が実際には負けた局の割合（逆転） |
| `drawn` | 裁定したが実際は引き分けだった局の数 |
| `saved` | 裁定で縮む手数（実際の手数 − 裁定した手数）の合計 ÷ 全局の手数の合計 |

- 判定には対局中と同じ裁定の処理を使い、move 行の `eval`（指した側から見た評価値と `score_bound`）を指し手の順に与えます。N は各側の手数です。
- 入力は tournament 形式の JSONL です。spsa の `games.jsonl` は読みません。
- 読めない行があると止まります。集計できる局が 1 局も無いときはエラーになります。
- move 行と result 行は `game_id` で対応付けます。同じ `game_id` で指し直した局は、手数が戻った時点で前の試行の手を捨てます。結果を待っている局の手だけを保持します。
- 実際の対局が別の裁定（投了の裁定や勝ちの裁定など）で終わっている局は、その終局の結果を「実際の結果」として比べます。
- `--json` では、行ごとの件数（`adjudicated`、`reversed`、`drawn`、`plies`、`plies_saved`）を出します。

## CSA client と単局のログ

`csa_client` のログと tournament の `--single-game` のログは、1 局ずつ勝敗と先後別の成績に加えます。どちらも組にならないので、五項分布と SPRT の対象外です。nElo は tournament の有効な組だけから計算します。

- CSA client のログは、meta の `source: "csa_client"`、または古いログでは CSA client 固有の `engine_cmd.note` で見分けます。明示的な `source` を古い見分け方より優先します。
- 単局のログは `settings.single_game: true` で見分けます。単局のログを含む入力には `--sprt` を使えません。
- CSA の入力では、`--allow-partial` を付けても、result が欠けているか不正なら `--sprt` を拒否します。

### CSA の未決の対局

- CSA の `outcome: "interrupted"` と `"censored"` は未決です。勝敗・引き分け・完了局数に数えません。
- 未決の対局を含む集計は無効（invalid）になり、終了コードは非ゼロです。`--allow-partial` では他の有効な局だけを表示しますが、SPRT は拒否したままです。
- result がまだ無い対局中の CSA のログも不完全な入力です。`--allow-partial` を付ければ、他の有効な入力の分だけ集計できます。
- 古い CSA の `draw` でも、reason が `interrupted` か `censored` なら未決として扱います。ただし、古いログの `draw` と `max_moves` だけでは本来の引き分けと打ち切りを区別できないので、引き分けとして数えます。CSA 以外と明示された source のログの理由は読み替えず、tournament の最大手数による引き分けもそのまま数えます。

### 古い CSA のログの対局者名

古い CSA のログで meta のラベルが置き換えられており、`winner` に元の名前が記録されている場合は、勝敗の先後とラベルの置き換えが一致するときだけ対応付けます。置き換え後の先手と後手のラベルが同じだと元の名前を決められないので、拒否します。

## エンジン起動時のページ種別

対局ログと同じディレクトリに `engine_init.jsonl` があれば、ラベルごとに置換表（TT）と EvalHash の Large Pages、通常ページへのフォールバック、huge-page hint、不明の件数を表示します。

- 件数はエンジンのプロセスの起動ごとに数えます。rshogi のページ種別の JSON メッセージが無いプロセスは「不明」に数えます。プロセスの生成に失敗した行（`pid: null`）は数えません。
- 対局ログが無くても、run ディレクトリか `engine_init.jsonl` を指定すれば、ページ種別の集計を表示します。
- `--json` のときは、ページ種別を標準エラー出力に表示します。

## ほかのプログラムから呼ぶ

GUI やスクリプトから呼ぶための `--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` は、[ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。

- 進みは読み終えたファイルの数で表します。`--sprt` では、読み込みの後に SPRT の集計の段が続きます。
- 停止の要求は入力ファイルの区切りで確かめ、集計結果を標準出力に出さずに終わります。出力ファイルは作らないので、後に残るものはありません。
- `--validate-only` は run ディレクトリを展開し、集計するファイルが 0 件のときと、指定したファイルが無いときをエラーにします。ログの中身は実行時に確かめます。
