# nyugyoku_metrics — 宣言勝ちや詰みに近い局面ほど高く評価できるかを測る

勝ち切りに向かう終盤で、NNUE の静的評価が局面の優劣をどれだけ区別できるかを測ります。評価するモデルから独立した基準で、宣言条件の改善や詰み手数の違いを比べます。宣言の可否や勝率の較正を測るときは [ek_testset](ek_testset.md) を使います。

## クイックスタート

```bash
cargo run -p tools --release --bin nyugyoku_metrics -- build-pairs \
  --input "$SHOGI_DATA/floodgate/extracted/kachi" \
  --out-dir runs/nyugyoku_metrics/kachi
```

```bash
cargo run -p tools --release --bin nyugyoku_metrics -- eval-pairs \
  --pairs runs/nyugyoku_metrics/kachi/pairs.jsonl \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --bucket-mode progresskpabs --progress-buckets 8 \
  --progress-file "$SHOGI_DATA/progress/progress.bin" \
  --out runs/nyugyoku_metrics/kachi/metrics.json
```

- 宣言勝ちには `build-pairs` → `eval-pairs`、投了局の詰みには `build-mates` → `eval-mates` を使います。モデルを比べるときは同じ `pairs.jsonl` または `mates.jsonl` を使い回してください。
- 例は進行度で 8 bucket に振り分ける LayerStacks 用です。ヘッダに `ls_bucket=` がある場合や LayerStacks 以外では、`--bucket-mode`・`--progress-buckets`・`--progress-file` をすべて外してください。

## オプション

`build-pairs` と `build-mates` で `--input` にディレクトリを指定すると、小文字の `.csa` で終わる通常ファイルだけを再帰的に読みます。配下のシンボリックリンクはたどりません。

### build-pairs

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | CSA ファイルまたはディレクトリ |
| `--out-dir DIR` | 必須 | `pairs.jsonl` と `meta.json` の出力先 |

### eval-pairs

| オプション | デフォルト | 説明 |
|---|---|---|
| `--pairs PATH` | 必須 | `build-pairs` が作った `pairs.jsonl` |
| `--eval-file PATH` | 必須 | 採点する NNUE ファイル |
| `--bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks の振り分け（必須）。`progresskpabs`・`progresskpabsq16`・`kingrank9`（格納数 9 限定、`--progress-buckets` と `--progress-file` はともに指定不可） |
| `--progress-buckets N` | — | `ls_bucket=` のない LayerStacks で進行度方式を使う場合に必須。学習時の数（1 以上、格納数以下） |
| `--progress-file PATH` | — | `ls_bucket=` のない LayerStacks で進行度方式を使い、2 bucket 以上なら必須。`kingrank9` では指定不可 |
| `--out PATH` | 必須 | 集計結果の JSON |
| `--bootstrap N` | `10000` | 対局単位で復元抽出する回数（0 で信頼区間を省く） |
| `--seed N` | `20260726` | 復元抽出の乱数の種 |
| `--dump-pairs PATH` | — | ペアごとの明細を保存する JSONL |

### build-mates

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | CSA ファイルまたはディレクトリ |
| `--out-dir DIR` | 必須 | `mates.jsonl` と `meta.json` の出力先 |
| `--tail-plies N` | `16` | 終局から何手分を調べるか（1 以上） |
| `--stride N` | `2` | 候補を選ぶ間隔（手、1 以上） |
| `--max-games N` | `0` | 走査する対局数の上限（0 は無制限） |
| `--oracle-depth N` | `15` | 詰みを調べる通常探索の深さ上限（1 以上） |
| `--oracle-nodes N` | — | 1 局面のノード数の上限（1 以上、省略で無制限） |
| `--threads N` | `0` | 同時に探索する局面数（0 は利用可能な CPU 数） |

### eval-mates

| オプション | デフォルト | 説明 |
|---|---|---|
| `--mates PATH` | 必須 | `build-mates` が作った `mates.jsonl` |
| `--eval-file PATH` | 必須 | 採点する NNUE ファイル |
| `--bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks の振り分け（必須）。`progresskpabs`・`progresskpabsq16`・`kingrank9`（格納数 9 限定、`--progress-buckets` と `--progress-file` はともに指定不可） |
| `--progress-buckets N` | — | `ls_bucket=` のない LayerStacks で進行度方式を使う場合に必須。学習時の数（1 以上、格納数以下） |
| `--progress-file PATH` | — | `ls_bucket=` のない LayerStacks で進行度方式を使い、2 bucket 以上なら必須。`kingrank9` では指定不可 |
| `--out PATH` | 必須 | 集計結果の JSON |
| `--bootstrap N` | `10000` | 対局単位で復元抽出する回数（0 で信頼区間を省く） |
| `--seed N` | `20260726` | 復元抽出の乱数の種 |
| `--dump PATH` | — | 局面とペアの明細を保存する JSONL |

## 棋譜と評価関数の選び方

宣言勝ちと詰みは別々に集計します。どちらも勝者が指す局面だけを使います。たとえば、tatara の `--score-drop-abs 32000` を使った NNUE 学習では、評価値の絶対値が 32000 以上の局面を損失の計算から除きます。詰みのスコアをこうして除くと、学習時の損失だけでは、詰みまでの手数が短い局面ほど高く評価できるかが分かりません。詰み距離の一致率でこの点を確かめられます。

勝者は `%KACHI` では宣言側（終端で手番だった側）、`%TORYO` では投了した側の相手です。

`'summary:` 行のある棋譜（wdoor の公開棋譜など）では、終局理由と勝者をその行から取ります
  （`toryo` → 投了、`kachi` → 宣言勝ち）。末尾が `%TORYO` でも `'summary:` が `abnormal` の対局は
  投了局に数えません。

両方の採点で `init_nnue` が読める LayerStacks や HalfKP 系などを使えます。ヘッダに振り分けの指定が無い LayerStacks ではモードが必須です。進行度方式で 1 bucket のときは常に bucket 0 を使います。`kingrank9` での進行度係数の指定や、LayerStacks 以外への振り分けの指定はエラーになります。

## 宣言条件が改善した局面を比べる

CSA は 1 ファイルに 1 対局を入れます。ディレクトリごとに名前順で深さ優先に走査します。全入力パスを一括で保持せず、棋譜は 1 対局分ずつ読みます。ディレクトリ内の項目を並べ替えるメモリも必要です。
各ファイルを解析して索引を作り、索引に載った棋譜を再解析して終局理由を調べます。`%KACHI` 以外の終局はスキップします。

`build-pairs` は `%KACHI` 終局でも以下の対局を除外します。分類別の除外数は `meta.json` で、対局ごとの理由は標準エラー出力の警告で確認できます。

- 宣言側と終端手番の突き合わせに失敗した対局（`games_skipped_winner_mismatch`）
- 棋譜を最後まで再生できなかった対局、終端局面の復元またはペアの構築に失敗した対局（`games_skipped_broken`）
- **終端局面で Point27 宣言が成立しない対局**（`games_skipped_point27_mismatch`）。
  wdoor shogi-server は宣言失敗（illegal kachi = 宣言側の負け）でも棋譜に `%KACHI` を
  書くため、最終手適用後の終端局面（宣言側手番）で `declaration_win`（27点法）を評価し、
  不成立の対局（宣言失敗・別ルール運用）を落とします。

同じ対局で勝者が指す局面を 2 手間隔で比べます。間に相手の通常手が 1 手だけあり、次の条件が 1 つ以上成立したペアを出力します。
いずれも `Position::entering_king_point_info` / `in_check` によるルールベース判定です。

| 条件 | 判定 |
|---|---|
| `point_gain` | 宣言点（27点法の駒点）が増加 |
| `zone_piece_gain` | 敵陣三段内の駒数（玉を除く）が増加 |
| `king_entry` | 勝者玉が敵陣三段内へ入った（false→true） |
| `check_resolved` | 勝者玉への王手が解除された（true→false） |

間の手を読み取れなかった場合（`Move::NONE`）や手数が飛んだ場合は、前後のつながりが分からないので除きます。条件は排他ではなく、1 ペアに複数付くことがあります
（`check_resolved` は宣言条件の王手回避と評価の王手ペナルティが交絡しうるため、
条件別の層のまま解釈してください）。また `point_gain` / `zone_piece_gain` のペアは、
同時に悪化遷移（被王手化 `check` false→true や玉の敵陣退出 `king_in` true→false）が
起きていても成立します。これらは除外せず、各ペアの `check_before/after` /
`king_in_before/after` フラグで後から絞って解析できます。

| ファイル | 内容 |
|---|---|
| `pairs.jsonl` | 1 行 1 pair。`source_csa`, `winner` (`b`/`w`), `ply_before`, `ply_after`, `sfen_before`, `sfen_after`, `conditions`, `points_before/after`, `zone_before/after`, `king_in_before/after`, `check_before/after` |
| `meta.json` | 入力、走査対局数、`%KACHI` 対局数、除外数（上記 3 分類）、総 pair 数、条件別の pair 数と対局数（クラスタ数） |

### 順序一致率

`sfen_before` と `sfen_after` はどちらも勝者が指す局面です。`eval_before` と `eval_after` は手番側の勝ちを正とする NNUE の出力（cp）なので、後手が勝った対局でもそのまま比較できます。
`eval_after > eval_before` を 1、同値を 0.5、逆転を 0 とします。全体と条件別に一致率・ペア数・対局数を集計し、標準出力と `--out` に同じ JSON を出します。FV_SCALE による正の定数倍では順序は変わりませんが、量子化による同値も測定に含みます。`--dump-pairs` で各ペアの `eval_before`・`eval_after`・`agreement` を確認できます。

```text
{
  "pairs": "...", "eval_file": "...", "progress_file": "...",
  "bucket_mode": "progresskpabs", "progress_buckets": 8, "bootstrap": 10000, "seed": 20260726,
  "overall":    { "agreement": 0.7, "n_pairs": 123, "n_games": 40, "ci95_lo": 0.6, "ci95_hi": 0.8 },
  "conditions": {
    "check_resolved":  { "agreement": ..., "n_pairs": ..., "n_games": ..., "ci95_lo": ..., "ci95_hi": ... },
    "king_entry":      { ... },
    "point_gain":      { ... },
    "zone_piece_gain": { ... }
  }
}
```

## 投了局から詰みを探す

```bash
cargo run -p tools --release --bin nyugyoku_metrics -- build-mates \
  --input "$SHOGI_DATA/floodgate/extracted/toryo" \
  --out-dir runs/nyugyoku_metrics/mates \
  --tail-plies 16 --stride 2 --oracle-depth 15 \
  --oracle-nodes 1000000 --threads 8
```

`%TORYO` 終局の対局（勝者 = 投了した側の相手）だけを対象に、終盤に勝者が指す局面を通常探索で調べ、**詰みを読み切れた局面のみ**を `mates.jsonl` に出力します。CSA の走査は
`build-pairs` と同じく 1 ファイル 1 対局で、ディレクトリごとに名前順で深さ優先に走査します。全入力パスを一括で保持せず、1 対局ずつ索引を作り、索引に載った棋譜を再解析します。
`--max-games N` は走査順の先頭 N 対局で打ち切ります（`meta.json` に params が残るので
サブセット実行も再現可能）。

最終手（`%TORYO` 対局では勝者の手）の局面を距離 0 とし、終局からの
手数距離 `d` が `d < tail_plies` かつ `d % stride == 0` の勝者手番局面を候補にします
（勝者手番局面は 2 手ごとにしか現れないため、既定 `--stride 2` なら終盤の対象区間にある全候補を選びます。既定で 1 局あたり最大 8 局面）。

`build-mates` は以下の対局を除外します。分類別の除外数は `meta.json` で、対局ごとの理由は標準エラー出力の警告で確認できます。

- 勝者を特定できない対局、または勝者と最終手を指した側が一致しない対局（`games_skipped_winner_mismatch`）
- 棋譜を最後まで再生できなかった対局（`Move::NONE` 混入等）、または候補局面の基準探索でエラーが発生した対局（`games_skipped_broken`）。探索エラーが 1 局面でもあれば、その対局全体を除外します。

### 詰みと判定する条件と限界

基準となる探索には NNUE を使わず、`MaterialLevel=1` の駒得評価を使います。評価関数により詰みの発見率は変わりうるので、モデルを比較するときは一度作った `mates.jsonl` を共通の基準にしてください。

- 入玉宣言勝ちが詰みに混ざらないよう、宣言判定を無効にします（`EnteringKingRule::None`）。勝者が相手玉を詰ますと読んだ局面だけを採ります。自玉が詰む場合、通常の評価値、最善手が通常手でない場合（`Move::WIN` など）、根での宣言勝ちと同じ 0 手詰めの値（`Value::MATE` ちょうど）は除きます。
- `mate_in` は探索で見つかった詰み手数です。枝刈りのため、指定した深さの範囲内でも詰みを見逃したり、最短より長い手順を返したりします。置換表の 16 ビットのキーが衝突した場合や、既定の指し手生成で省かれる不成だけが受けになる場合は、詰みと誤判定する可能性があります。同じ局面集で比べても、これらによる指標の偏りは残ります。
- `--oracle-depth` と `--oracle-nodes` の先に達した方で打ち切ります。反復の途中で止まれば、最後に完了した反復で詰みと読めた場合だけ採ります。ノード数を小さくすると長時間の探索を抑えられますが、深い詰みを見つけにくくなります。
- 局面ごとに探索を初期化し、1 スレッドで解きます。`--threads` で局面の並列数を変えても、同じ入力なら出力がビット単位で一致します。

### 抽出結果

| ファイル | 内容 |
|---|---|
| `mates.jsonl` | 1 行 1 局面。`source_csa`, `winner` (`b`/`w`), `ply`, `sfen`, `mate_in`（勝者手番から数えた ply）, `oracle_bestmove`（USI）, `oracle_depth`, `oracle_nodes`（無制限は `null`） |
| `meta.json` | params（`tail_plies` / `stride` / `max_games` / `oracle_depth` / `oracle_nodes`）、走査対局数、`%TORYO` 対局数、除外数（上記 2 分類）、候補局面数、詰み読み切り数（採用数）、採用局面を持つ対局数 |

## 詰み手数と初手を採点する

```bash
cargo run -p tools --release --bin nyugyoku_metrics -- eval-mates \
  --mates runs/nyugyoku_metrics/mates/mates.jsonl \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --bucket-mode progresskpabs --progress-buckets 8 \
  --progress-file "$SHOGI_DATA/progress/progress.bin" \
  --out runs/nyugyoku_metrics/mates/metrics.json
```

1. **詰み手数との順序一致率（concordance）** は、同じ対局の `mate_in` が異なる全ペアで測ります。勝者が指す局面で得た NNUE の手番相対出力（cp）をそのまま比較し、短く詰む局面の静的評価が高ければ 1、同値なら 0.5、低ければ 0 とします。
2. **詰み手の首位率（top-1）** は全合法手（`generate_legal_all`）を 1 手ずつ指して、子局面を評価します。子局面では相手の手番なので、NNUE の出力にマイナスを付け、大きい順に並べます。`oracle_bestmove` が単独首位なら 1、同率首位なら 0.5、それ以外は 0 です。相手玉に王手がかかった詰み手の子局面も含めます。

`mates.jsonl` も `pairs.jsonl` も、`source_csa` の文字列昇順で対局ごとに行をまとめてください。入力ディレクトリが入れ子だと、走査順が文字列昇順と異なることがあります。採点時に順序エラーが出たら、対局内の行順を保って `source_csa` の昇順に並べ直してください。

`--dump` の明細は `kind` が `"position"` なら局面、`"pair"` ならペアです。

```json
{
  "mates": "...", "eval_file": "...", "progress_file": "...",
  "bucket_mode": "progresskpabs", "progress_buckets": 8, "bootstrap": 10000, "seed": 20260726,
  "concordance": { "agreement": 0.8, "n_pairs": 210, "n_games": 60, "ci95_lo": 0.7, "ci95_hi": 0.9 },
  "mate_top1":   { "rate": 0.4, "n_positions": 95, "n_games": 70, "ci95_lo": 0.3, "ci95_hi": 0.5 }
}
```

## 95% 信頼区間と対局数

対局クラスタ bootstrap（`source_csa` 単位の復元抽出、既定 `--bootstrap 10000`、`--seed 20260726`）で出します。分位点は replicate 統計量を昇順ソートし、0 始まりの添字 `round((R-1)·q)`（R = replicate 数、q = 0.025 / 0.975、round は四捨五入）の要素を採ります（nearest-rank 法 `ceil(R·q)-1` とは異なり、線形補間もしません。例: R=10000, q=0.025 → index 250）。条件別の bootstrap seed は `seed ^ (slot · 0x9E3779B97F4A7C15)` で派生します（全体 slot は seed のまま）。同 seed・同入力で結果は bit 一致します（`--bootstrap 0` で CI を省略）。条件ごとのクラスタ集合は「その条件のペアを 1 件以上持つ対局」です。実効クラスタ数（`n_games`）を必ず併記するので、クラスタが少ない層の CI は幅ではなく `n_games` を見て判断してください。`pairs.jsonl` は対局数の事前集計と評価の 2 回、順次走査します。bootstrap の復元抽出回数を対局ごとに逐次生成するため、完了済み対局の集計はメモリに保持せず、ピークメモリは対局数ではなく `--bootstrap` に比例します。

bootstrap の対局クラスタは指標ごとに独立です（concordance = pair を 1 組以上持つ対局、
top-1 = mate 局面を 1 つ以上持つ対局）。concordance の bootstrap seed は `--seed` その
まま、top-1 は `seed ^ (1 · 0x9E3779B97F4A7C15)` で派生します。`n_games` が小さい層の
CI は幅ではなく `n_games` を見て判断してください。

## 関連資料

起動時の bucket 数・係数の組合せと入力エラー時の扱いは、[native routing の設定条件](nnue-routing.md#起動時の設定条件)を参照してください。
