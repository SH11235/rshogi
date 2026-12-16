# ek_testset — 入玉局面で宣言勝ちの判定と勝率を検証

学習に使わない CSA 棋譜から入玉前後の局面を集め、NNUE の静的評価が宣言勝ちや実際の勝敗と合うかを測ります。探索の精度を測るときは HCPE に変換し、[yardstick_label](yardstick_label.md) と [yardstick_score](yardstick_score.md) を順に使います。

## クイックスタート

```bash
cargo run -p tools --release --bin ek_testset -- build \
  --input "$SHOGI_DATA/floodgate/extracted/band" \
  --out-dir runs/ek_testset/band \
  --min-ply-from-entry=-20 \
  --sample-stride 4
```

```bash
cargo run -p tools --release --bin ek_testset -- eval \
  --testset runs/ek_testset/band/testset.jsonl \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --progress-file "$SHOGI_DATA/progress/progress.bin" \
  --progress-buckets 8 \
  --out runs/ek_testset/band/metrics.json
```

例はヘッダに `ls_bucket=` が無く、進行度で 8 bucket に振り分ける LayerStacks 用です。ヘッダに設定があるモデルや HalfKP では `--progress-file` と `--progress-buckets` を外します。

## build

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | 単一の CSA ファイルは拡張子を問わず読みます。ディレクトリは再帰的に走査し、拡張子が小文字の `.csa` の通常ファイルだけを読みます。配下のシンボリックリンクはたどりません |
| `--out-dir DIR` | 必須 | 局面集の出力先 |
| `--min-ply-from-entry N` | `-20` | いずれかの玉が初めて敵陣にある局面の `ply` を基準とする開始位置（0 なら入玉直後、負なら入玉前から） |
| `--sample-stride N` | `4` | 局面を選ぶ間隔（手、1 以上） |
| `--drop-draw BOOL` | `false` | 引き分けの対局を除くか（`true` / `false`） |

| ファイル | 内容 |
|---|---|
| `testset.jsonl` | 1 行 1 局面。`sfen`, `stm`, `ply`, `source_csa`, `is_declarable`, `dt_label`, `oc_label`, `floodgate_eval_cp`（任意） |
| `sfens.txt` | `testset.jsonl` と同順の SFEN |
| `meta.json` | 入力、件数、パラメータ（生成元 CSA はレコードごとの `source_csa` に記録） |

`points_stm`・`king_in_enemy_stm`・`enemy_zone_pieces_stm` などの点数関連の項目は出力しません。

## eval

| オプション | デフォルト | 説明 |
|---|---|---|
| `--testset PATH` | 必須 | `build` が作った `testset.jsonl` |
| `--eval-file PATH` | 必須 | NNUE ファイル |
| `--bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks の振り分け。進行度の引数だけを渡すと `progresskpabs`。`progresskpabs`・`progresskpabsq16`・`kingrank9`（格納数 9 限定、`--progress-buckets` と `--progress-file` はともに指定不可） |
| `--progress-buckets N` | — | `ls_bucket=` のない LayerStacks で進行度方式を使う場合に必須。学習時の数（1 以上、格納数以下） |
| `--progress-file PATH` | — | `ls_bucket=` のない LayerStacks で進行度方式を使い、2 bucket 以上なら必須。`kingrank9` では指定不可 |
| `--scale X` | `600` | 勝率への変換に使う正の有限値 |
| `--out PATH` | — | 標準出力と同じ JSON の保存先 |

NNUE は `init_nnue` がロードできる全アーキテクチャ（LayerStacks、HalfKP 系など）に対応します。
ヘッダに `ls_bucket=` がある場合は routing オプションをすべて省略します。
`ls_bucket=` がない LayerStacks では `--bucket-mode`（`progresskpabs` / `progresskpabsq16` / `kingrank9`）で bucket の
選択方式を指定します。`--bucket-mode` を省いて進行度のオプションだけを指定した場合は
`progresskpabs` として扱います。進行度方式では `--progress-buckets` に学習時の
振り分け数を指定します。`--progress-buckets 1` は常に bucket 0 を選ぶため、
その場合のみ `--progress-file` は省略できます。
LayerStacks 以外の NNUE では `--bucket-mode`・`--progress-buckets`・`--progress-file` を指定しません
（指定するとエラーになります）。JSON の `bucket_mode` には実際に使った方式が入り、ヘッダの spec を使う場合は `"spec"`、
LayerStacks 以外では `null` です。

### 結果の読み方

標準出力の JSON には次の 2 種類の指標があります。DT・OC の採点式の `eval` は、手番側の勝ちを正とする cp 単位の入力です。符号一致率では、どちらも評価値 0 を不一致とします。

- **宣言勝ち（DT、Declaration Truth）** は、27 点法（`Position::declaration_win(EnteringKingRule::Point27)`）で手番側が宣言できる局面を勝ちとするルール上の正解です。勝ちを示す符号の割合と、勝ちの方向に 600 cp を超えた割合を見ます。
- **勝敗較正（OC、Outcome Calibration）** は、実結果を手番側の勝ち・負け・引き分けに分け、`sigmoid(eval / scale)` から得た予測勝率と比べます。符号一致率は決着局だけで求めます。交差エントロピー・Brier スコア・較正の計算では、予測勝率を `[1e-12, 1 − 1e-12]` に制限します。入玉しても千日手や持将棋で勝ち切れない場合も測るため、既定では引き分けも 0.5 として計算に含めます。

較正では 0〜1 を 10 等分し、標本のある区間についてのみ平均予測勝率と実際の得点率を表示します。区間ごとに逐次集計するため、採点のピークメモリは入力件数に依存しません。

`--scale`（既定 600 = いわゆるポナンザ定数）は cp→予測勝率の変換定数です。600 が現代の
評価関数に対して適切かは議論があるため絶対較正の解釈には注意し、モデル間・学習前後の比較では
**同じ尺度に固定**して差分を見ます（符号一致率と DT 指標は scale に依存しません）。
尺度を数通り試し、交差エントロピーが最小になる値を求める方法もあります。

## export-hcpe

| オプション | デフォルト | 説明 |
|---|---|---|
| `--testset PATH` | 必須 | `build` が作った `testset.jsonl` |
| `--out PATH` | 必須 | [38 byte HCPE 形式](hcpe-format.md) の出力先 |
| `--drop-draw BOOL` | `false` | 引き分けの行を除くか（`true` / `false`） |
| `--allow-missing-eval BOOL` | `false` | 評価値が無い行を除いて続けるか（`true` / `false`） |

```bash
cargo run -p tools --release --bin ek_testset -- export-hcpe \
  --testset runs/ek_testset/band/testset.jsonl \
  --out runs/ek_testset/band/testset.hcpe \
  --drop-draw false \
  --allow-missing-eval true
```

`build` は、終局局面や、指し手の前の `'*` と指し手の後の `'**` のどちらのコメントからも評価値を取得できなかった手では、`floodgate_eval_cp` キーを省略します。
定跡手や、評価値を出力しないエンジンの指し手でも、評価値が欠損することがあります。
`export-hcpe` はキーの省略と明示的な `null` の両方を欠損として扱い、既定（`--allow-missing-eval false`）では欠損があるとエラーで止まります。
欠損レコードを除外して変換するには上記のように `--allow-missing-eval true` を
指定してください。

`yardstick_label` が読む cshogi HuffmanCodedPosAndEval（38B/レコード）へ、入力順を保って
逐次変換します。局面は既存の HCP packer を使い、`floodgate_eval_cp` は手番側視点の i16 LE
として保存します。i16 に収まらない値は範囲の端に丸め、件数を標準エラーへ表示します（教師値スケールの
汚染検知が目的のため、`--drop-draw` で出力から除外されたレコードの分も計上する入力側の
件数です）。
`bestMove16` は指し手なしを表す 0、`gameResult` は `oc_label` と `stm` から絶対視点へ変換、
dummy（padding）は 0 です。

`yardstick_label` は保存した評価値から `eval_band` と `mate_ref` を決めます。`yardstick_score` も詰みの除外、`a_ref` の較正、保存教師値との比較に使うため、欠損を 0 で埋めると採点が歪みます。`floodgate_eval_cp` がない、
または `null` のレコードは既定で行番号付きエラーです。`--allow-missing-eval true` を
指定した場合のみ該当レコードを**出力から除外**して続行し、除外件数
（`eval_missing_skipped`）を標準エラーへ表示します。

出力は `<out>.partial` へ書き、fsync してから正常完了時のみ最終パスへ rename します
（中断時の途中書きが正常な hcpe サイズのまま残らないようにするため。途中失敗した
`.partial` も削除します）。入力と出力（`.partial` 含む）が同一実体の場合、および出力が
symlink の場合は truncate する前にエラーで拒否します。

`--drop-draw` の既定値は `false` です。標準エラーの `draw` は入力で検出した draw 件数なので、
`true` のときは出力件数に含まれません。`stm` と SFEN の手番が一致しないレコードは、
誤った教師値を作らないため行番号付きエラーにします。この検証は `--drop-draw` /
`--allow-missing-eval` の除外判定より先に行うため、除外対象のレコードでも迂回されません。

## 関連資料

起動時の bucket 数・係数の組合せと入力エラー時の扱いは、[native routing の設定条件](nnue-routing.md#起動時の設定条件)を参照してください。
