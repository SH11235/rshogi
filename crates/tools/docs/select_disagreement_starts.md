# select_disagreement_starts — 評価値の差が大きい開始局面の抽出

[label_bench_dl](label_bench_dl.md) の JSONL から、DL の評価値と深い探索の評価値が大きく異なる局面を選び、自己対局の開始局面にします。

## クイックスタート

```bash
select_disagreement_starts --input labels.jsonl --min-gap-cp 400 --limit 10000 --output starts.hcp
```

出力先には新しいファイル名を指定してください。既存ファイルは上書きしません。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | 各行に `sfen` と整数の `eval_dl`・`eval_deep`（cp）を持つ JSONL |
| `--output PATH` | 必須 | 開始局面の出力先 |
| `--min-gap-cp N` | 必須 | 評価値の差の下限（cp、0 以上の整数） |
| `--limit N` | 必須 | 選ぶ行数の上限（1 以上） |
| `--output-format TYPE` | `hcp` | `hcp` または `position` |

## 局面の選び方

整数の `mate_deep` がある行と `eval_band` が `"mate"` の行は除外します。両評価を `label_bench_dl` の既定尺度 600 で勝率 0.001〜0.999 に対応する範囲（−4144〜4144 cp）に収めてから、絶対差を計算します。この差を閾値と順位の両方に使います。

閾値以上の行から最大 `--limit` 行を選びます。評価差の降順、同点は入力順で書きます。同じ局面の行は個別に数えます。入力は 1 行ずつ読み、保持件数は上限までです。候補に入る SFEN がルール違反（手番でない側の玉への王手など）の場合は、行番号と理由を表示して終了します。該当行が 0 件の場合はエラーで終了します。

## 出力形式

| 値 | 出力 | 読む道具 |
|---|---|---|
| `hcp` (既定) | 1 局面 32 byte の HCP | [nnue_mcts_gensfen](nnue_mcts_gensfen.md) の `--startpos-file` |
| `position` | 1 行 1 局面の `position sfen <SFEN>` (SFEN は局面を読み直して書き出したもの) | [gensfen](gensfen.md) の `--startpos-file` |

どちらの形式でも、選ぶ局面と並び順は同じです。HCP は手数を持たないのに対し、`position` 行の SFEN は入力の手数をそのまま運びます。gensfen の `--skip-initial-ply` と PSV の手数欄は局面の手数で決まるので、手数の大きい局面から始めると序盤の手数による除外は効きません。

```bash
select_disagreement_starts --input labels.jsonl --min-gap-cp 400 --limit 10000 \
  --output-format position --output starts.txt
gensfen --eval-file "$SHOGI_DATA/nnue/model.bin" --startpos-file starts.txt --games 10000 --nodes 200000 \
  --training-data-format hcpe3 --random-multi-pv 4 --random-multi-pv-diff 100
```
