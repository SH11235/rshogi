# analyze_selfplay

`tournament` 等が出力した JSONL を読み、エンジン別勝敗、直接対決、Elo/nElo、
NPS や深さなどの追加統計を表示する。

## 使い方

```bash
./target/release/analyze_selfplay runs/selfplay/{DIR}/*.jsonl
```

SPRT の post-hoc 判定も表示する場合:

```bash
./target/release/analyze_selfplay --sprt runs/selfplay/{DIR}/*.jsonl
```

`--sprt-base-label` / `--sprt-test-label` で役割を明示できる。省略時は SPRT meta、
`base_label` 記録、ラベル名などから推定し、推定根拠を標準エラー出力に表示する。

Wald パラメータは `--sprt-nelo0` / `--sprt-nelo1` / `--sprt-alpha` /
`--sprt-beta` で上書きできる。nelo は `--sprt-nelo0 -10` のようにスペース区切りの
負値をそのまま渡せる。

入力が 1 つの tournament run だけから成り、その meta.json に `sprt_stopped_at`
（SPRT が最初に境界へ達した時点の集計）があれば、SPRT レポートと JSON の `sprt.stopped_at` に
表示する。tournament の採否はこの停止時の判定で決まる。`decision` は停止後に回収した
ペアも含めた最終集計の判定なので、両者が異なる場合は標準エラー出力に警告を出す。
複数 run の合算や、ラベル・Wald パラメータを停止時と変えた解析、invalid な run では表示しない。

## 表示の視点

- エンジンの `A(...)`, `B(...)` ラベルはエンジン ID の辞書順で決まる。
- 通常の直接対決は辞書順で左側のエンジン視点で、勝率と Elo/nElo の符号を表示する。
- `--sprt` 時の SPRT 対象ペアは `test vs base` の順に表示し、直接対決と SPRT
  レポートをどちらも test 視点に揃える。
- JSON 出力の `head_to_head` は互換性のため従来どおり辞書順を維持する。SPRT の
  `test` / `base` および統計値は test 視点である。

`nElo` と SPRT の pentanomial 集計は、同じ開始局面を先後入れ替えた 2 局を
1 ペアとして扱う。`pair_index` と `attempt` が同じ 2 局だけを組にし、error を含む
世代は正常終了した相方も含めて勝敗・直接対決・SPRT から除外する。片スロットしか
完了していない世代も除外し、件数を情報表示する。`attempt` が無い旧ログは 0 として扱う。

追加統計には `error局`、`errorペア`、`再試行ペア`、`枯渇ペア` を表示する。
`枯渇ペア` が 1 以上なら、そのテストはインフラ障害により invalid である。

## 終局理由

「終局理由」には `reason` 別の件数と、入力ファイルを通じた全 result 行数に対する
割合を表示する。error 局・再試行前の世代・重複行・未完了ペアの行も各 1 件として数える。
これは終局状況の監視用であり、WLD / SPRT のペア除外条件は変わらない。
`error` で始まる reason は `error` にまとめ、reason の無い旧ログは `unknown` とする。

表示順は `resign`, `win`, `sennichite`, `sennichite_perpetual_check`,
`adjudication_resign`, `adjudication_win`, `adjudication_draw`, `max_moves`, `timeout`, `illegal_move`,
`no_bestmove`, `error`、続いてその他の理由を辞書順とし、0 件は省略する。
`max_moves 到達率` は 0 件でも別行で明示する。result 行の無い入力ではこのセクションは表示しない。
`--json` では `extra.reasons` に `{ "理由": 件数 }` を出力する。

`sennichite` / `adjudication_draw` / `max_moves` は通常の引分として、
`sennichite_perpetual_check` / `adjudication_resign` / `adjudication_win` は勝者の勝ちとして集計する。

### LLR の版差を調べる場合

SPRT はゼロの pentanomial カテゴリに0.001件を補って正規化する。
確率自体に下限を置く版とは LLR や採否が変わる場合がある。
[計算と保存ログの再計算](tournament.md#llr-の計算と保存ログの再計算)の注意に従い、
同じ仮説・観測ペア・停止時点で比較する。算術の修正と逐次検定の較正は別である。

## 不完全入力と部分集計

指定ファイルの欠落・破損・有効データなし、片側しかない未完了ペア、SPRT 集計失敗、隣接する tournament の
meta.json が非完了 / invalid の場合、結果を部分集計として扱う。
JSON の extra.invalid=true と extra.input_issues に理由を出し、
sprt.decision は invalid（採否なし）となる。既定の終了コードは非ゼロ。
--allow-partial を明示すると部分集計の出力後に成功終了するが、正式採否へは変わらない。
すべての入力に有効な対局データがない場合は従来どおり解析を中止する。

meta.json が存在しない旧ログは許容する。存在するのに読めない・破損している場合は
旧ログ扱いへフォールバックしない。run_status が running / interrupted / worker_failed /
未知の値、invalid=true、incomplete_pairs または unreturned_games が正なら不完全入力。
これらの項目を持たない旧 schema は、この検査だけを理由には無効にしない。
JSONL だけを別ディレクトリへコピーすると run 状態を確認できないため、解析時は
対応する meta.json も保持する。

完成ペアだけが残った中断も run_status で区別する。SPRT の境界到達や実行中の目標変更で
正常終了する場合があるため、起動時の settings.games 未満という理由だけでは無効にしない。

winner のない旧形式では slot 0 を meta の先後、slot 1 をその逆として、
通常 WLD と pentanomial の勝者を共通の規則で解決する。winner があれば優先する。
通常 tournament が winner を記録した結果の再解釈を目的とする変更ではない。

先手・後手の「決着局勝率」は引分を分母に含めず、括弧も勝数/決着局数として表示する。
全局数は別に併記する。1 勝 1 分なら 100.0%（1/1 決着局、全 2 局）で、
得点率（勝数 + 0.5 × 引分数）/全局数とは異なる。全引分・0 局は勝率を「-」とする。

旧版の警告付き解析を採否に使っていた場合は、元入力と警告・run 状態を確認する。
過去結果を一括無効とせず、影響がある入力に限って再集計する。

## エンジン起動時のページ種別

対局ログと同じディレクトリに `engine_init.jsonl` があれば、ラベルごとに
TT と EvalHash の Large Pages、通常ページへのフォールバック、huge-page hint、
不明の件数を表示する。件数は起動プロセス単位で、rshogi のページ種別を示す
JSON メッセージがなければ不明に数える。プロセスの生成に失敗した行（`pid: null`）は
集計から除く。対局ログがない場合も、run ディレクトリか
`engine_init.jsonl` を指定すればページ種別の集計を表示する。`--json` 指定時は
ページ種別を標準エラー出力に表示する。通常の集計では、読み込みに成功し、両エンジンの
識別名と正の予定対局数を持つファイルが一つもなければ、`--json` の標準出力は `null` になり、
終了コードは非ゼロとなる。通常のペア対局ログは、これらの情報を持つ `meta` 行だけでも、
完了局数 0 のカードとして集計される。`--adjudication-sweep` では、読み込んだデータの
集計局数が全条件で 0 の場合、`--json` の標準出力は `[]` になり、終了コードは非ゼロとなる。

## 開始局面別の集計

```bash
./target/release/analyze_selfplay --by-startpos /path/to/run-a /path/to/run-b
./target/release/analyze_selfplay --by-startpos --json /path/to/run-a
```

ファイルまたは run ディレクトリを複数指定できる。ディレクトリは直下の JSONL を
パス順に読む（`control_history.jsonl` と `engine_init.jsonl` を除く）。通常の集計の後に、各 JSONL と同じディレクトリの `meta.json` にある
`start_positions[startpos_idx]` の文字列をキーとして集計する。result 行に `startpos` があれば、
その文字列を優先し、meta がなくても集計できる。`startpos_name` があれば表の局面表示と
JSON の行に名前を添える。同じ局面に複数の名前があれば辞書順でカンマ区切りにする。別マシン・別 run の同一文字列も
合算する。文字列の辞書順に番号と開始局面の対応を示し、次の表を出す。

- 対局数、先手勝ち、後手勝ち、引き分け、先手得点率（先手勝ち + 0.5 × 引分）/ 対局数。
- 終局理由別の件数、平均手数 (`plies`)、平均所要秒数（1局の move 行の `elapsed_ms` 合計の平均）。
- 開始局面から10・20・40手までの相異なる手順数と、各長さの集計対象局数。
  その長さに届かない局や、先頭から連続した指し手のログがない局はその列に数えない。

先手勝ち / 後手勝ちは盤上の手番（outcome の black/white）で数える。
平手からの開始局面の手順が偶数手なら、候補手（最後の1手）を指した側は後手。
時間切れの move 行は経過時間に加算するが、適用されていない指し手は手順に含めない。

通常の勝敗集計と同じく、error を含むペアの世代・重複スロット・未完了ペアを除外し、
正常な再試行を採用する。この表の終局理由も採用した対局だけを数える（通常の終局理由欄は全 result 行）。
result 行に `startpos` がなく、meta が読めない・開始局面一覧がない・`startpos_idx` がないまたは範囲外の対局は、
開始局面別集計からだけ除外し、件数を標準エラー出力の警告と表に示す。
summary のみの入力も開始局面情報がないため除外件数に数える。

`--json` ではトップレベルの `by_startpos` に `excluded_games` と `rows` を追加する。
各行は `startpos`, `games`, `black_wins`, `white_wins`, `draws`, `black_score_rate`（0～1）,
`reasons`, `average_plies`, `average_seconds`, `prefixes` を持つ。
`prefixes` は `{ "plies": 10, "unique": 3, "games": 8 }` 形式で10・20・40手の順。
フラグを省略した場合はこの欄を出力しない。

move 行を全件保持せず、処理中の対局には先頭40手を `[u16; 40]`（80バイト）で保持する。
有効手数と経過時間合計を含む一時バッファは64bit環境で1局96バイト。
指し手は `Move` の下位16bitで表し、成り・不成、打ち、pass を区別する。
同じ盤上の手を表す表記違い（`pass` と `0000`、許容される末尾文字など）は統合する。
相異なる手順は固定長配列の集合で厳密に数える。10・20・40手の要素はそれぞれ
20・40・80バイトで、すべて新規の手順なら1局あたり計140バイトが増える。
これらは木構造の管理領域・空き容量・アロケータの管理領域を含まない。
集合のメモリは開始局面ごとの異なる先頭手順数に応じて増え、全入力に対して一定ではない。

CSA client の JSONL は単局ごとに勝敗集計する。meta の `source: "csa_client"`、または
過去ログの CSA client 固有 `engine_cmd.note` で識別する。CSA 入力は pentanomial
と SPRT の対象外で、nElo は tournament の有効な対局ペアだけから計算する。
`--sprt` は `--allow-partial` 指定時も、CSA の result が欠落・不正な場合も拒否する。
result がまだない live CSA ログは不完全入力となり、通常は非0で終了する。
`--allow-partial` では他の有効な入力があればその分だけ集計できる。

tournament の `--single-game` ログも `settings.single_game: true` で識別し、単局として勝敗・先後別集計に含める。
単局ログを含む入力では `--sprt` を使用できない。

通常のテキスト表示の先後別総局数には引分も含め、決着局勝率の分母からは引分を除く。
先後情報のない summary を含む対戦カードでは先後別集計を不明と表示する。

旧 CSA ログの置換済み meta ラベルと元の名前の `winner` は、勝敗の先後と
名前の置換結果が一致するときだけ対応付ける。置換済み先後ラベルが同じ場合は
元の名前を一意に復元できないため拒否する。明示的な `source` は旧識別文より優先する。

CSA の `outcome: "interrupted"` / `"censored"` は未決であり、勝敗・引分・完了局数から
除外する。未決の入力を含む集計は invalid となり、通常は非0で終了する。
`--allow-partial` では他の有効局だけを表示するが、SPRT は引き続き拒否する。
旧 CSA の `draw` でも reason が `interrupted` / `censored` なら同じ扱いにする。
旧ログの `draw` / `max_moves` だけでは真の引分と打切りを復元できず、引分として保持する。
明示的な非 CSA source の旧理由補正は行わず、tournament の最大手数引分も変えない。

## 評価値の一致による裁定の後付け集計

`--adjudication-sweep` は、両側の評価の一致による裁定 (tournament / `spsa --dispatch async` の
`--adjudicate-agreement "movecount=N,score=X"`) を記録済みの対局に当てはめ、X と N の組ごとに集計する。
通常の勝敗集計は行わない。判定は対局中の裁定と同じ実装で、move 行の `eval` (自己視点の評価値・
`score_bound`) を合法手の順に与える。入力は tournament 形式の JSONL で、spsa の `games.jsonl` は読まない。
読めない行があると止まり、集計できる局が 1 局も無ければエラーにする。

```bash
./target/release/analyze_selfplay --adjudication-sweep \
  --sweep-scores 500,600,700,800,900,1000 --sweep-movecounts 2,3,4,6,8 \
  runs/selfplay/{DIR}/*.jsonl
```

| 列 | 意味 |
|---|---|
| `games` | 集計した局 (error の局と未決の局を除く) |
| `adjudged` | 裁定が出た局の割合 |
| `mismatch` | 裁定した局のうち、実際の結果と食い違う局 (`reversed` + `drawn`) の割合 |
| `reversed` | 裁定の勝者が実際には負けた局の割合 (逆転) |
| `drawn` | 裁定したが実際は引分だった局の数 |
| `saved` | 裁定で縮む手数 (実際の手数 − 裁定した手数) の合計 ÷ 全局の手数の合計 |

- 既定は `--sweep-scores 500,600,700,800,900,1000`、`--sweep-movecounts 2,3,4,6,8`。N は各側の手数。
- move 行と result 行は `game_id` で対応付け、同じ `game_id` の指し直しは手数が戻った時点で前の試行の手を捨てる。
  読みながら局ごとに捨てるので、保持するのは結果待ちの局の手だけ。
- 実際の対局がすでに別の裁定 (投了・勝ち裁定など) で終わっている局は、その結果を「実際の結果」として比べる。
- `--json` で行ごとの生の件数 (`adjudicated`・`reversed`・`drawn`・`plies`・`plies_saved`) を出す。

## ほかのプログラムから呼ぶ

GUI やスクリプトから呼ぶための `--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` は
[ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。

進みはファイル数です（`--sprt` では、読み込みの後に SPRT の集計の段が続きます）。停止要求は入力ファイルの区切りで見て、集計結果を標準出力に出さずに終わります
（出力ファイルは作らないので、残るものはありません）。`--validate-only` は run ディレクトリを展開し、
集計するファイルが 0 件のときと、指定したファイルが無いときをエラーにします。ログの中身は実行時に確かめます。
