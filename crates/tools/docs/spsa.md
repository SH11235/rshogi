# spsa

USIエンジンのパラメータを対局結果から調整する。起点を `--init-from`、作業領域を
`--run-dir` に分ける。ビルド、対局条件、再開、停止は [実行runbook](spsa_runbook.md) を参照。

## 更新方式

- `--dispatch batch` (既定): `--batch-pairs` 個の pair を同じ摂動で指し、全局の完了後に 1 回更新する。
- `--dispatch async`: pair ごとに独立な摂動で指し、結果の到着順に dispatch 時の係数で更新する。
  lag の上限、失敗した pair の指し直し、journal と snapshot による再開を持つ。
  [runbook §15](spsa_runbook.md#15-非同期-per-pair-更新---dispatch-async) を参照。
  Fischer の対局では、開始時に測った NPS で持ち時間を補正する `--nps-scaling`、1 局の上限、時間切れの率での停止、
  両側の評価の一致による裁定 `--adjudicate-agreement` を使える
  ([runbook §17](spsa_runbook.md#17-fischer-と-nps-による時計の補正---nps-scaling))。
  対局を ssh などで別の機械の worker に任せる `--remote-worker` も使える
  ([runbook §18](spsa_runbook.md#18-別の機械の-worker---remote-worker))。

## 棋譜と摂動の記録

既定で、確定した結果に対応する全局の棋譜を `<run-dir>/games.jsonl` に、batch モードでは batch ごとの摂動を
`<run-dir>/batches.jsonl` にも追記する。`--no-game-records` で両方を書かない。有無は meta に保存し、
resume で切り替えると拒否する (切り替えると確定した局の棋譜が欠けるため)。記録機能より前の batch の meta (v3 を含む) には
この項目が無く、resume 以降の batch から記録する。その場合も run-dir に中身のある games.jsonl か batches.jsonl があれば記録していた run として扱い、
`--no-game-records` での resume を拒否する。

### games.jsonl (1 局 1 行、schema `spsa_game` version 1)

| 項目 | 意味 |
|---|---|
| `schema` / `version` | `"spsa_game"` / `1` |
| `mode` | `"batch"` / `"async"` |
| `pair_id` | run 全体の pair 番号 (0 始まり) |
| `pair_slot` | 0 = plus が先手の局、1 = plus が後手の局 |
| `attempt` | async のみ。journal の `dispatch` / `received` の attempt |
| `iteration` | batch のみ。batch 番号 (1 始まり) |
| `dispatch_k` | async のみ。係数 (c_k, r_k) を決めた時点の完了 pair 数 |
| `game_id` | engine に渡した対局番号 |
| `plus_is_black` | plus 側が先手か |
| `startpos_idx` | 開始局面ファイルを読み込んだ並びでの index |
| `startpos_sfen` | 開始局面ファイルの手順を適用した後の SFEN。`moves` はこの局面から指す |
| `outcome` | `black_win` / `white_win` / `draw` |
| `plus_score` | plus 視点の 1 / 0 / -1 |
| `reason` | 終局理由 (`resign` / `win` / `timeout` / `illegal_move` / `no_bestmove` / `max_moves` / 千日手系 / `adjudication_agreement`) |
| `plies` | 下の配列の長さ |
| `retries` | この結果を得るまでに engine の通信障害で指し直した回数 |
| `moves` | 指し手 (USI) |
| `elapsed_ms` | 各手の消費時間 (spsa 側の計測) |
| `score_cp` / `score_mate` | 評価値 (手番側視点)。score の無い手は両方 null |
| `score_bound` | `lowerbound` / `upperbound`。score があって null なら上下界の指定なし |
| `depth` / `nodes` | 探索深さ・nodes |

- 手ごとの値は `moves` と同じ長さの配列で、i 番目が i+1 手目に対応する。`score_cp` 以降の列は全要素 null なら省くので、
  欠けた列は長さ `plies` の null 列として読む。評価値・深さ・nodes は主 PV の info を項目ごとに上書きした最後の値で、
  同じ 1 行に揃った値とは限らない。距離不明の `score mate +/-` は `score_cp`・`score_mate` とも null になる (rshogi は常に距離付きで出す)。
- `moves` の最後の要素は `resign` / `win` / `illegal` / `none` になり得る。`reason` が `timeout` のときは最後の要素が
  指し手の形でも盤面に適用されていない。
- tournament の JSONL (analyze_selfplay が読む) とは形式が違う。項目名は tournament の result 行に揃えている。

### batches.jsonl (batch のみ、1 batch 1 行、schema `spsa_batch` version 1)

`iteration`・`batch_pairs`・`k_pair_start` (係数を決めた時点の完了 pair 数) と、active param を params の順に並べた
`params` (名前)・`c_k`・`r_k`・`flip` (±1)・`plus`・`minus` を持つ。`plus` / `minus` は丸め・clamp 後の確定値で、
engine へ送る文字列と同じ桁に揃えている (mapping の名前・符号の変換前の値)。

async の journal の `received` の `games[]` は、`plus_is_black`・`plus_score`・`reason`・`plies` に加えて、
先手・後手の順の消費時間の合計 `elapsed_ms` と nodes の合計 `nodes` を持つ。`--nps-scaling` の run では
`dispatch` が確定した時計 `clock`、`calibration` 行が NPS の較正を持つ ([runbook §17.2](spsa_runbook.md#172-時計の決め方と記録))。

async では摂動を別ファイルに書かない。journal の `dispatch` 行の `flips`・`plus`・`minus` が active param の確定値で、
名前は gen0 snapshot (`snapshots/snapshot-000000.json`) の `definitions` を保存順のまま `active` のものだけ抜いた並びに対応する。
c_k・r_k は meta の schedule と gen0 の c_end・r_end から求める。

### 書き込みの順序

- batch: batch の全局が終わったら、checkpoint (stats → state → values → meta) より前に、その batch の全局と batch の
  1 行を書いて fsync する。batch の途中で止まったら、その batch の分は書かない。
- async: pair の 2 局が揃い、それが実行中の現 attempt の結果なら、journal の `received` より前に 2 行を書いて fsync する。
  `duplicate` になる結果は書かない。書き込みに失敗したら `received` も snapshot も書かずに終了する。

どちらも棋譜を checkpoint より先に durable にするので、checkpoint で確定した局の棋譜は欠けない。逆に、棋譜を書いた後
checkpoint の前に落ちると、確定していない行が残る。spsa は既存の行を消さない (追記転送で回収できるように)。

### 読み方 (重複と未確定の行の除き方)

1. 改行で終わらない行・JSON として読めない行は捨てる (書き込み途中で落ちた末尾。resume では改行だけ補うので次の行とは連結しない)。
2. async: journal の `received` がある pair だけを確定とし、`(pair_id, attempt, pair_slot)` が `received` の attempt と一致する行を
   採る。同じ組が複数あれば後の行。`plus_is_black`・`plus_score`・`reason`・`plies` は `received` の `games` と一致する。
   θ の更新に使った局だけを見たいときは、さらに `accept` がある pair に絞る。`received` の前に落ちた pair は resume で attempt を
   上げて指し直すので、古い attempt の行は孤立して残る。
3. batch: `(pair_id, pair_slot)` ごとに後の行を採り、`pair_id < meta.completed_pairs` のものを確定とする。batches.jsonl は
   `k_pair_start` ごとに後の行を採り、`k_pair_start + batch_pairs <= meta.completed_pairs` のものを確定とする。
   `pair_id` は batch の大きさによらず、その batch の開始時の完了 pair 数 (`k_pair_start`) から数えるので、確定した pair は 0 から連続する。捨てた batch を resume で
   指し直すと同じ `pair_id` の行が後に追記される (`--force-schedule` で batch の大きさを変えた場合も、開始局面や確定値が
   同じとは限らない場合も、この規則で読める)。`iteration` は表示用で、重複の判定には使わない。
4. 確定した pair の 2 行が揃わなければ、回収の途中なら未回収、最終の確認では異常として扱う。async の resume は journal の
   `received` ごとに 2 行があるかを確かめ、欠けていれば警告する (run は止めない)。

記録するのは確定した結果に対応する局だけで、通信障害で捨てた attempt の局 (第 2 局で失敗した pair の第 1 局を含む) は書かない。
1 局はおよそ 3〜5 KB (120 手、評価値・深さ・nodes の列あり)。

## 入力形式

パラメータ行より前に、次の形式宣言を1回だけ置く。

```text
# spsa-format: c-end-r-end-v1
name,int,10,0,100,5,0.002
```

列は `name,type,value,min,max,c_end,r_end`。`c_end` は終端摂動幅、`r_end` は
終端学習率係数であり、旧形式の `step,delta` と同じ意味ではない。
空行、`#` コメント、行末の `//` コメント、`[[NOT USED]]` は利用できる。
生成される `state.params` と `final.params` にも形式宣言が付く。

`type` は `int` (整数に確率的に丸めて送る)、`bool`、それ以外 (実数を小数 6 桁で送る)。`bool` は USI の check 型の
option 用で、`min=0`・`max=1` に限る。値は `int` と同じく丸め、engine には `true` / `false` で送る (check 型を
`1` / `0` で受けない engine がある)。`value=0.5`・`c_end>=0.5` にすると、どの pair でも plus と minus の一方が
`true`、もう一方が `false` になる。

### 摂動だけを掛けて主効果を測る

`r_end=0` の行は θ が動かない (学習率 0)。全 active param の `r_end` を 0 にして `--dispatch async` で回すと、
pair ごとに独立な向きの摂動を掛けた対局だけが記録される。その記録から [spsa_main_effects](spsa_main_effects.md) で
各 param の主効果 (有効/無効や係数の 1 単位あたりの勝敗の変化) と区間をまとめて求める。

```text
# spsa-format: c-end-r-end-v1
UCI_LimitStrength,bool,0.5,0,1,0.5,0
UseEvalHash,bool,0.5,0,1,0.5,0
```

- 交互作用は推定しない。効果が組で決まる option (片方だけでは意味が無いものなど) は対象から外すか、1 つの param にまとめる。
- 当たりの付いた数件は、通常の対局 (SPRT など) で個別に確かめる。
- batch では batch の全 pair が同じ向きなので、独立な摂動は batch の数しか無い。測るときは async を使う。
- `bool` 行を含む `.params` (`final.params` など) を、型を `int` / 実数しか知らない他の道具 (`tournament --engine-params-file` など) に渡さない。
  `0.5` のような値がそのまま送られる。

宣言なし、未知の宣言、重複・行途中の宣言は既定で拒否する。列7が小さいことだけでは
現形式と判定できないため、数値による自動判別や自動補正はしない。

`--init-from` の全行とengine mappingは、`--force-init` による既存成果物の変更前に
検証する。非有限値、数値の構文・範囲不正、名前や翻訳先の重複、空の入力は拒否し、
既存のstate・meta・CSV・finalを保持する。`--meta-file` の指定先も同様に保持する。

## エンジンの隣の engine_options.txt

エンジンの隣に `engine_options.txt` (rshogi が option を固定するファイル) があると、開始時にエラーで止まります
(remote worker も同じ)。ファイルで `SPSA_*` を固定されると、対局ごとに送る値が無視されて調整が進まず、
resume の指紋にも入らないためです。

## 広告されていない定数

調整する定数 (翻訳後の名前) をエンジンが `usi` で広告していなければ、その対局を始める前にエラーで止まります。
送れない値を飛ばして対局を続けると、定数が変わらないまま調整が進んだように見えるためです。SPSA の値を焼き込んだ
rshogi-usi (`RSHOGI_EMBED_SPSA_PARAMS`) は `SPSA_*` を広告しないので、調整には焼き込まない build を使います。
オプションを 1 つも広告しないエンジンは判別できないので、今までどおり全部を送ります。

## 既存ファイルの利用

列6/7が既に `c_end/r_end` と確認できた未宣言ファイルには、
`--assume-c-end-r-end` を明示できる。このフラグは `--init-from` と既存
`state.params` の未宣言入力だけに適用され、数値や元ファイルを変更しない。
未知・旧形式を宣言しているファイルは、このフラグを指定しても拒否する。

既存runを再開するときは、`state.params` と `meta.json` を手編集せず
`--resume --assume-c-end-r-end` を使う。通常のハッシュ・schedule検査は引き続き有効。
次のcheckpointから形式宣言が保存され、ハッシュも通常どおり更新される。

旧 `step,delta` ファイルはこのフラグで読み替えない。値列を新canonicalへ移し、
`c_end/r_end` を明示的に設計し直して新runを開始する。
[形式と移行の詳細](spsa_runbook.md#7-params-ファイルの形式と移行) を参照。

## run-dir の写しの照合 (`--verify-resume`)

`--resume --verify-resume` は、resume と同じ照合 (meta と CLI の一致、journal の再生と snapshot の bit 一致) だけを行って終わる。
worker を起動せず (`--remote-worker` があっても)、journal には書かない。`stats.csv`・`values.csv` は再生から作り直す。
動いている run-dir の写しが resume できるかを確かめるのに使い、`--run-dir` には写し先を渡す。
`--worker-stdio` と batch では使えない。写し方と注意は
[runbook §15.3](spsa_runbook.md#153-run-dir-と-resume) を参照。
