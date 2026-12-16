# nyugyoku_gensfen — 入玉前後の開始局面を CSA から抽出

Floodgate の CSA 棋譜の一覧（manifest）から、玉が初めて敵陣に入った手を基準に局面を選びます。[gensfen](gensfen.md) の `--startpos-file` に渡せる `startpos.txt` と、出典をたどるための表を作ります。

## クイックスタート

```bash
cargo run -p tools --release --bin nyugyoku_gensfen -- \
  --manifest /path/to/manifest.tsv \
  --out-dir  /path/to/out
```

- 一覧はヘッダ無しのタブ区切り 4 列です。出力先にはまだ存在しない名前を指定します。
- 成功すると `/path/to/out/` が現れます。中断したら `/path/to/out.work/` を残し、同じ引数に `--resume` を足してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--manifest <PATH>` | 必須 | 入力 manifest（TSV 4 列） |
| `--out-dir <DIR>` | 必須 | 出力先。既存ディレクトリがあると起動エラー |
| `--partitions <N>` | 128 | 重複を除くときの分割数（1〜4096） |
| `--resume` | off | `<out-dir>.work` の checkpoint から再開 |
| `--checkpoint-interval <N>` | 1000000 | checkpoint を保存する manifest 処理行数の間隔（1 以上） |
| `--legacy-server-eval-comments` | off | 手の後へ `'*` 評価コメントを書く旧形式の rshogi-csa-server 棋譜として解釈 |

## 棋譜の一覧と抽出条件

次の順で各行に 4 列を書きます。列名を入れるときは行頭に `#` を付けてください。空行と `#` で始まる行は読み飛ばします。

```text
# csa_path	black_entry_ply	white_entry_ply	total_plies
games/example.csa	111	-1	150
```

相対パスの基準は一覧のあるディレクトリです。先手玉と後手玉が初めて敵陣三段に入った手数をそれぞれ書き、入らなかった側は `-1` とします。標準形式と旧形式の rshogi-csa-server 棋譜は別の一覧に分け、後者の実行にだけ `--legacy-server-eval-comments` を付けます。

両玉それぞれについて、入った手の 40 手前・20 手前・その手・20 手後を基準手（アンカー）とします。16 手目以降で、その後に 8 手以上残ることが条件です。一覧の `total_plies` と実際の棋譜の両方で確かめます。アンカーまで再生して、手番側が 27 点法で宣言勝ちできれば除きます。

盤面・手番・持ち駒が同じなら SFEN の手数が違っても同じ局面とし、一覧で先に出たものを残します。

## gensfen に渡す

```bash
cargo run -p tools --release --bin gensfen -- \
  --startpos-file /path/to/out/startpos.txt \
  --eval-file "$SHOGI_DATA/nnue/model.bin"
```

## 出力の読み方

- `startpos.txt` は 1 行 1 局面の `position sfen <SFEN>` です。分割先の番号順に並び、同じ入力と分割数ならビット単位で再現できます。
- `run-meta.json` に件数や分割数などを記録します。完成したディレクトリに `state.json` は含まれません。
- `provenance.tsv` の `startpos_line` は 1 から数えた行番号です。gensfen の result JSONL の `start_pos_index` と照合すると、棋譜と基準手をたどれます。

```text
startpos_line	source_csa	anchor_ply	anchor_kind	entry_side	anchor_move_eval_cp_black	total_plies	source_year
```

標準形式では `'* <cp> ...` は直後の手、`'** <cp> ...` は直前の手に対応します。`anchor_move_eval_cp_black` は基準手を指す前の探索の評価値です。出力局面の静的評価とは区別してください。`source_year` には、CSA パスの構成要素を先頭から調べ、最初に見つかった 1900〜2100 の 4 桁の年を記録します。評価値や年が分からない欄は空です。

## 中断と再開

一覧を既定で 100 万行処理するか 10 分経過するごとに、また重複の除去が 1 区画終わるごとに、`out.work/state.json` に進み具合を保存します。

```bash
cargo run -p tools --release --bin nyugyoku_gensfen -- \
  --manifest /path/to/manifest.tsv \
  --out-dir  /path/to/out \
  --resume
```

再開時は一覧の処理済み部分を先頭から読み直し、累積 SHA-256 を照合します。CSA の内容は、アンカー候補がある行で読み取れたものだけを照合に使います。この検査自体は中断のたびにやり直すので、大量の棋譜の終盤では時間がかかります。保存済みの範囲の CSA 解析・局面再生・分割書き込みはやり直しません。

- 一覧の正規化後のパス、処理済みの内容、`--partitions`・`--legacy-server-eval-comments` を変えると再開できません。一覧末尾への追記は分割中だけ可能で、重複の除去を始めた後は拒否します。
- 変更した区画と一時出力を同期し、保存したバイト位置以降は再開時に切り戻して処理します。一時データの FNV-1a 64 ビットの検査は偶発的破損を見つけるためのもので、暗号学的な保証はありません。
- 公開前にエラーで終了しても、作成済みの `out.work/` は残ります。有効な `state.json` があれば `--resume` で再開できます。公開直前に `state.json` を削除した後は、代わりに `run-meta.json` を読みます。
- 同じファイルシステム内で `out.work/` を `out/` に改名して公開します（Linux では `RENAME_NOREPLACE`）。既存の出力先は上書きしません。Unix では公開後に親ディレクトリの同期に失敗すると、`out/` が残った状態でエラー終了します。
- Windows でもファイル本体を同期しますが、ディレクトリの同期は Unix だけです。Windows で異常終了したときに作成や改名が残るかどうかは、OS とファイルシステムに依存します。

## メモリと一時ディスク

重複を除くときのメモリは最大の区画の異なる局面数で決まります。500 万通りの SFEN キーを処理した例では、一括で 831,592 KiB・8.31 秒、128 分割で 9,416 KiB・1.77 秒でした。重複判定用の集合だけを測った値で、CSA 解析とディスクの読み書きは含みません。

数億〜十億候補では分割数を増やして 1 区画を小さくします。ただし書き込み用に区画ごとに 64 KiB（既定で合計 8 MiB、4096 分割で 256 MiB）が要ります。同時に開くファイル数は分割数に比例しません。

一時ディスクの使用量は出典パスを含む JSONL の行長と候補数に比例し、1 億候補で数十 GiB 以上になることがあります。小さな代表例で `out.work/partitions` の 1 候補あたりのバイト数を測り、同じファイルシステムに空きを確保してください。

## うまくいかないとき

一覧の形式違反や抽出結果が 0 件のときはエラーになります。CSA の読み込みや解析に失敗したときは標準エラー出力に警告し、その行を飛ばします。整合性の検査には読めた内容を使います。`total_plies` が実手数と違うときも警告し、実手数の条件に合わないアンカーを除いて続けます。
