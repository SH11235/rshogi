# hcpe3_duplicate_stats — HCPE3 の局面の重複と教師の食い違いを数える

HCPE3 を [hcpe3_to_dl_rows](hcpe3_to_dl_rows.md) と同じ手順で再生し、学習行になる局面（正の訪問数を持つ候補がある局面）について、同一局面の重複と教師ラベルの食い違いを数えます。結果は JSON で標準出力へ書きます。

## クイックスタート

```bash
cargo build -p tools --no-default-features --release --bin hcpe3_duplicate_stats
mkdir -p "$SHOGI_DATA/runs/rshogi-dl/tmp"
target/release/hcpe3_duplicate_stats \
  --work-dir "$SHOGI_DATA/runs/rshogi-dl/tmp" \
  --conflict-rates \
  "$SHOGI_DATA"/teachers/dl/*.hcpe3 > duplicate_stats.json
```

一時領域には学習行 1 件につき 24 バイト（10 億行で約 24 GB）、再分割中は最大でその 2 倍の空きが要ります。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `HCPE3...` | 必須 | 入力ファイル（複数可） |
| `--work-dir DIR` | 必須 | 一時ファイルを置く既存のディレクトリ |
| `--conflict-rates` | off | 重複局面に占める勝敗・最多訪問手の食い違いの割合と、各系列・手数帯内の集計を追加する |
| `--partitions N` | `256` | 一時区画の数（1〜4096） |
| `--source-pattern REGEX` | — | ファイル名から系列名を取り出す正規表現。一致しないファイルがあるとエラー |
| `--ply-band-width N` | `20` | 手数帯の幅（1〜65535）。最初の局面が 0 手目で、16 番目以降は最後の帯にまとめる |
| `--skip-invalid-games` | off | 非合法な実着手や正の訪問数を持つ非合法・重複候補がある対局を丸ごと除く。省くとエラー |

## 学習用と検証用の重なりを調べる

既定では入力パスごとに 1 系列で、上限は 65,536 系列です。上限を超える場合は `--source-pattern` で複数のファイルを同じ系列にまとめてください。

`train-01.hcpe3` と `train-02.hcpe3` をまとめて `valid-01.hcpe3` と比べるには、`--source-pattern '^([a-z0-9]+)-'` を加えます。最初のキャプチャが系列名になり、キャプチャが無ければ一致全体を使います。

## 数え方

局面の同一性は `stm-tokens-v1` の 96 バイト（手番側の視点に揃えた盤面と持駒、元の先後）で決めます。先後を入れ替えた同形は別の局面として数えます。手数や千日手の履歴は含みません。同じ局面の行は 1 つの区画に集まるので、極端に多く現れる局面があるとその区画が大きくなります。token 列の SHA-256 の先頭 128 bit を局面の鍵として区画に振り分けるので、鍵の衝突が起きるとその局面は同一として数えます。

局面ごとに比べるラベルは次の 3 つです。

| ラベル | 比べる値 |
|---|---|
| 勝敗 | 手番側の対局結果（勝ち・引き分け・負け） |
| 最多訪問手 | 訪問数が最大の候補手の方策ラベル。同数なら HCPE3 の候補順で先のもの |
| 評価値 | 着手ヘッダーに記録した値 |

## JSON の読み方

`--conflict-rates` を付けると、`outcome_conflict_rate` と `best_move_conflict_rate` はそれぞれの食い違いのある局面数を重複局面数で割った値になります。分母が 0 のときはどちらも 0 です。

| フィールド | 意味 |
| --- | --- |
| `rows` | 学習行になる局面の延べ数。`hcpe3_to_dl_rows` が同じ入力から出す行数と一致する（選別なし） |
| `unique_positions` | 異なる局面の数 |
| `duplicate_rate` | `1 - unique_positions / rows`（0 行なら 0） |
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

## 一時領域と再現性

区画数の目安は学習行数 ÷ 2²⁰（切り上げ）です。区画数ぶんのファイルを同時に開くので、ファイル数の上限に達したら減らしてください。2²⁰ 行を超える区画はハッシュの別のビットで再分割し、単一局面の区画は順に集計します。

入力が途中で切れている場合は `--skip-invalid-games` を付けてもエラーで止まります。正常終了と通常のエラー終了では一時ファイルを消します。強制終了すると `hcpe3_duplicate_stats.*` が残ることがあります。同じ入力と引数なら出力は一致し、区画数を変えても数値は変わりません。
