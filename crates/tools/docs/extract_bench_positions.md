# extract_bench_positions — 棋譜からラベルの品質を測る局面を抽出

Floodgate の CSA 棋譜と自己対局の JSONL から、教師モデルのラベルの精度を局面の種類ごとに測るための局面集を作ります。深い探索の評価値を付けるには [label_bench_positions](label_bench_positions.md) を使います。

## クイックスタート

```bash
cargo run --release -p tools --bin extract_bench_positions -- \
  --csa-dir "$SHOGI_DATA/floodgate/raw" \
  --jsonl 'runs/selfplay/**/*.jsonl' \
  --out-dir runs/label_bench \
  --min-rating 3000 \
  --per-cell 200 \
  --seed 1
```

単独でビルドするには `cargo build -p tools --bin extract_bench_positions --release` を実行します。既定の生成先は `target/release/extract_bench_positions`（Windows では末尾に `.exe`）です。

`--csa-dir` はディレクトリ（再帰探索）または glob を複数指定できます。各指定に少なくとも 1 件の `.csa` または `.CSA` ファイルが必要です。該当ファイルがない指定が一つでもあると、処理全体がエラーになります。

`--jsonl` にはファイル、ディレクトリ（`*.jsonl` を再帰探索）、glob を指定できます。カンマで区切って列挙することも、`--jsonl` を繰り返すこともできます。
空白だけの指定を除き、`--jsonl` 1 回ごとに合計 1 件以上のファイルが必要です。ディレクトリに `*.jsonl` がなくても、同じ `--jsonl` にカンマ区切りで指定したほかの入力からファイルが見つかれば使えます。
一方、各 glob はそれぞれ 1 件以上のファイルに一致する必要があります。一致しない glob や存在しないパスが一つでもあると、処理全体がエラーになります。
`--jsonl` の glob に大会の `engine_init.jsonl` が含まれていても、`type: "engine_init"` の行は読み飛ばします。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--csa-dir <PATH/GLOB>` | — | floodgate CSA のディレクトリまたは glob（複数可） |
| `--jsonl <PATH/GLOB>` | — | selfplay JSONL のファイル、ディレクトリまたは glob（カンマ区切り・複数指定可） |
| `--out-dir <DIR>` | 必須 | 出力ディレクトリ |
| `--min-rating <u32>` | 3000 | floodgate 両者に要求する最小レート（不明レートは除外） |
| `--per-cell <usize>` | 200 | `label_bench` の層化セルあたり採択数 |
| `--nyugyoku-max <usize>` | 50000 | 入玉オーバーサンプルの最大局面数 |
| `--startpos-eval-abs-max <u32>` | 150 | `startpos` 出力に許す絶対評価値上限 |
| `--startpos-ply <u32>` | 100 | `startpos` 出力の中心 ply |
| `--startpos-window <u32>` | 4 | `startpos` 出力の中心から前後に許す手数 |
| `--seed <u64>` | 1 | 決定的サンプリング用 seed |
| `--legacy-server-eval-comments` | off | 手の後へ `'*` 評価コメントを書く旧形式の rshogi-csa-server 棋譜として解釈（[CSA 評価値](#csa-評価値)参照） |

## 入力の扱い

CSA では、`P+`・`P-` で始まる行、または `PI` の後に駒指定が続く行がある棋譜を平手以外と判定し、`non_hirate` に数えて除きます。平手でレート条件を満たしていても、通常の着手がない棋譜は `no_moves` に数えて除きます。

JSONL の `interrupted`・`censored` は `in_progress` と同じ未決として除き、`jsonl_error_or_in_progress` に数えます。結果が確定していても、`result` 行で `"error": true` の対局は同じ項目に数えて除きます。古い CSA ログの `draw` でも理由が `interrupted`・`censored` なら除きます。古い `max_moves` は引き分けと打ち切りを区別できないので残します。

JSONL で JSON の解析や型変換に失敗した行は `jsonl_parse_error`、結果の無い対局は `jsonl_orphan_game` に数えて飛ばします。`side_to_move` が `sfen_before` の手番と一致しない場合は `jsonl_side_mismatch` に数え、その着手だけを飛ばします。行の読み取りに失敗した場合や、対局の変換中に `sfen_before` から局面を復元できない場合は処理を中止します。CSA の解析に失敗した場合も警告を出して次の棋譜に進みます。

### CSA 評価値

指し手直前の `'* <cp> ...`（旧形式の csa_client）と、指し手直後の `'** <cp> ...`（wdoor と現行の csa_client）を読みます。どちらも指す前の局面を探索した値なので、PSV の `score` と同じく、指す前の局面とそこで指した手に対応付けます。Floodgate の評価値はそのまま `eval_cp_black` に使います。

指し手の後に `'*` を書く旧形式の rshogi-csa-server 棋譜には `--legacy-server-eval-comments` を付けます。標準形式と混ぜず、別々に実行してください。

`stats.json` の `sign_validation` で、最後に取得できた評価値の符号と勝敗の一致数を確認できます。対象は `%TORYO` で勝敗が確定した対局のうち、評価値が少なくとも一つあり、最後に取得できた値が 0 でない対局です。Floodgate の両者レート 3000 以上の約 1,750 局では、記録のまま（`agree_black_view`）で 100%、指した側を基準と仮定した場合（`agree_mover_view`）で約 54%（ほぼ先手勝率で、相関が見られない水準）でした。

### CSA の不成

既定の合法手一覧に無い歩や大駒などの不成も、USI 表記に変換して `pseudo_legal_with_all` の検査を通れば受け付けます。棋譜に自玉の王手を放置した手が無いことが前提です。

## 出力の読み方

| ファイル | 内容 |
|---|---|
| `label_bench.jsonl` | `progress_band`・`eval_band`・`nyugyoku`・`in_check`・`stm` の組ごとに抽出した局面 |
| `label_bench_nyugyoku.jsonl` | 入玉対局から抽出した、通常の指し手の直前の局面 |
| `startpos_ply100_balanced.txt` | 1 行に 1 局面の SFEN（`data/floodgate/floodgate_r3900_*.txt` と同形式） |
| `stats.json` | 母集団と採択の件数、出典別の対局数、終局種別、評価値の符号の検証結果 |

通常の指し手の直前にどちらかの玉が敵陣にいる局面が一度でもあれば、入玉対局とします。最終手の直後は判定に使いません。CSA では `%KACHI` で終わった対局も含めます。
入玉対局の標本には Floodgate と自己対局の序中盤も含むため、多くの行が `nyugyoku == "none"` です。敵陣に玉がいる局面だけを使うときは `nyugyoku != "none"` で絞ってください。

出力名は `--startpos-ply` を変えても `startpos_ply100_balanced.txt` です。開始局面は各対局で最初に条件を満たした 1 局面を採り、重複する SFEN を除きます。既定では 100±4 手で、評価値の絶対値が 150 cp 以下の局面です。

### 局面の分類

| 項目 | 区分 |
|---|---|
| `progress_band` | 手数で `1-40`・`41-80`・`81-120`・`121+` |
| `eval_band` | 評価値の絶対値（cp）で `0-150`・`151-600`・`601-1500`・`1501+`。30000 以上は `mate`、評価値が無ければ `unknown` |
| `nyugyoku` | 敵陣三段目以内にいる玉が無ければ `none`、先手玉だけなら `black_entered`、後手玉だけなら `white_entered`、両玉なら `both_entered` |
| `declarable` | 手番側が 27 点法で宣言勝ちできるか（`Position::declaration_win`） |

`black_points` / `white_points` は CSA 27 点法と同じ駒点定義で、敵陣内の自駒と持ち駒を数えます。玉は点数に含めず、大駒は 5 点、小駒は 1 点です。

## 決定性とメモリ

CSA と JSONL のパスをそれぞれ並べ替え、JSONL は各ファイル内で `game_id` 順に処理します。リザーバサンプリング（Algorithm R）を使い、入力順と `--seed` が同じなら全出力がビット単位で一致します。

標本の上限は「分類の組の数 × `--per-cell` ＋ `--nyugyoku-max`」です。このほかに重複を除く前の開始局面候補と、処理中のファイルの対局を保持します。大きな JSONL は同じ対局を分断しないようにファイルを分けてください。
