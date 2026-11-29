# hcpe3_duplicate_stats

HCPE3 を [hcpe3_to_dl_rows](hcpe3_to_dl_rows.md) と同じ手順で再生し、学習行になる局面（正の訪問数を持つ候補がある局面）について、同一局面の重複と教師ラベルの食い違いを数えます。結果は JSON で標準出力へ書きます。

## 使い方

```bash
cargo build -p tools --no-default-features --release --bin hcpe3_duplicate_stats
target/release/hcpe3_duplicate_stats \
  --work-dir "$SHOGI_DATA/runs/rshogi-dl/tmp" \
  --source-pattern '^([a-z0-9]+)-' \
  "$SHOGI_DATA"/teachers/dl/*.hcpe3 > duplicate_stats.json
```

| 引数 | 既定 | 意味 |
| --- | --- | --- |
| `--work-dir` | 必須 | 一時区画の置き場。学習行 1 件につき 24 バイトを使います（10 億行で約 24 GB）。再分割中の一時領域は最大でその 2 倍です。正常終了とエラー終了では消しますが、強制終了すると `hcpe3_duplicate_stats.*` が残ります |
| `--conflict-rates` | 無効 | 重複局面のうち勝敗・最多訪問手が食い違う割合を `outcome_conflict_rate`・`best_move_conflict_rate` として出力します。分母が 0 なら両方 0 です |
| `--partitions` | 256 | 一時区画の数（1〜4096）。区画が 2²⁰ 行を超えるとハッシュの異なるビットで再分割し、単一局面だけの区画は逐次集計します。区画数の目安は学習行数 ÷ 2²⁰（端数切り上げ）です。区画数ぶんのファイルを同時に開くため、実行環境のファイル数上限に達する場合は減らしてください |
| `--source-pattern` | なし | 系列名をファイル名から取り出す正規表現。最初の capture（無ければ一致全体）が系列名。省略時は入力パスごとに 1 系列。一致しないファイルがあればエラー |
| `--ply-band-width` | 20 | 手数帯の幅。対局の最初の局面を 0 手目とし、16 番目以降の帯は最後の帯にまとめます |
| `--skip-invalid-games` | 無効 | 非合法な実着手・候補手、重複候補を含む対局を丸ごと除外します。無指定ではエラーで終了します |

同じ入力と引数なら出力は一致します。区画数を変えても数値は変わりません。

## 数え方

局面の同一性は `stm-tokens-v1` の 96 バイト（手番側の視点に揃えた盤面と持駒、元の先後）で決めます。先後を入れ替えた同形は別の局面として数えます。手数や千日手の履歴は含みません。同じ局面の行は 1 つの区画に集まるので、極端に多く現れる局面があるとその区画が大きくなります。token 列の SHA-256 の先頭 128 bit を局面の鍵として区画に振り分けるので、鍵の衝突が起きるとその局面は同一として数えます。

局面ごとに比べるラベルは次の 3 つです。

- 勝敗: 手番側から見た対局結果（勝ち・引き分け・負け）
- 最多訪問手: 訪問数が最大の候補手の policy ラベル。同数なら HCPE3 の候補順で先のもの
- 評価値: 着手ヘッダーの評価値

## 出力

| フィールド | 意味 |
| --- | --- |
| `rows` | 学習行になる局面の延べ数。`hcpe3_to_dl_rows` が同じ入力から出す行数と一致します |
| `unique_positions` | 異なる局面の数 |
| `duplicate_rate` | `1 - unique_positions / rows` |
| `duplicated_positions` | 2 回以上現れた局面の数 |
| `outcome_conflict_positions` | 勝敗が食い違う局面の数 |
| `best_move_conflict_positions` | 最多訪問手が食い違う局面の数 |
| `rows_in_duplicated_positions` | 2 回以上現れた局面に属する行数 |
| `outcome_conflict_rows`・`best_move_conflict_rows` | 食い違いのある局面に属する行数 |
| `occurrences` | 出現回数の帯ごとの局面数と行数 |
| `duplicated_position_eval_spread` | 2 回以上現れた局面について、評価値の最大と最小の差の帯ごとの局面数 |
| `sources` | 系列ごとの対局数、除外した対局数、行数。`rows_in_positions_shared_with_other_sources` は別の系列にも現れる局面に属する行数 |
| `ply_bands` | 手数帯ごとの行数 |

`sources` と `ply_bands` の行数は、その系列・手数帯の行が属する局面の状態（全入力を通した重複・食い違い）で数えます。学習用と検証用の入力を別の系列にすれば、`rows_in_positions_shared_with_other_sources` で両者の重なりを確認できます。

`--conflict-rates` を指定すると、行がある系列・手数帯の `within` に、その範囲内だけで数えた異なる局面数、重複局面数、勝敗・最多訪問手の衝突局面数と衝突率を出します。出現回数と評価幅の配列は全体の表と同じ帯順の局面数です。
