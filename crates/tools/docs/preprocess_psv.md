# preprocess_psv — 静止探索の末端局面に PSV を置き換える

PSV の各局面から静止探索（qsearch）を行い、最善手順（PV）を進めた末端局面を書き出します。局面が変わった行だけを取り出したり、元の入力のどの行が変わったかを記録したりできます。

## クイックスタート

```bash
cargo run --release -p tools --bin preprocess_psv -- \
  --input teacher.psv --moved-mask moved.bits \
  --moved-leaf moved.psv --moved-leaf-index moved.idx
```

- この例では入力の行番号に対応するマスクと、変更行の末端 PSV・入力番号を保存します。全件の変換結果も欲しいときは `--output leaf.psv` を足してください。この場合、マスクは **出力の行番号** に対応します。
- 入力は読み取り専用で開き、指し手の欄を使わず盤面から探索します。dual-label PSV も読めますが、静止探索を行った行では、局面が変わらなくても第 2 評価値は残りません。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `-o`、`--output PATH` | — | 変換後の全件を保存する PSV。省くなら `--moved-mask` が必須 |
| `--moved-mask PATH` | — | 局面が変わった行を示すビット列の保存先 |
| `--moved-leaf PATH` | — | 変更行だけの末端 PSV。`--moved-leaf-index` と組で指定する |
| `--moved-leaf-index PATH` | — | 末端 PSV に対応する入力番号。`--moved-leaf` が必要 |
| `--max-ply N` | `16` | 静止探索の最大の深さ |
| `-t`、`--threads N` | `1` | 並列処理のスレッド数（0 は自動） |
| `--nnue PATH` | — | NNUE モデル。省くと駒得で評価する |
| `--fv-scale N` | `0` | 静止探索と再評価で使う FV_SCALE。0 は自動、正の値で上書きするには `--nnue` が必要。負の値は不可 |
| `--ls-bucket-mode MODE` | — | LayerStacks の振り分け方式。`progresskpabs`・`progresskpabsq16`・`kingrank9` |
| `--ls-progress-buckets N` | — | 進行度方式で必須。振り分ける bucket 数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度方式の係数ファイル。bucket 数が 1 以外なら必須 |
| `--limit N` | `0` | 入力の先頭から処理する行数の上限（0 は全件） |
| `-v`、`--verbose` | off | 行ごとの処理エラーの詳細を表示する |
| `--no-fix-stm-sign` | off | 手番が変わっても元の score と game_result の符号を補正しない |
| `--rescore` | off | 末端を NNUE で再評価する。`--nnue` が必要 |
| `--skip-in-check` | off | 王手局面を除く。`--output` が必要 |
| `--score-clip N` | `10000` | `--rescore` の評価値を ±N に収める（0〜32767） |
| `--describe-json` | off | 引数と入出力の仕様を JSON で表示する。単独で指定する |
| `--validate-only` | off | 処理を始めずに実行条件を検査する |
| `--job-status-file PATH` | — | 進みと終了状態を書くファイル |
| `--job-stop-file PATH` | — | 停止要求を受け取るファイル |

## 末端局面に評価値を付け直す

```bash
cargo run --release -p tools --bin preprocess_psv -- \
  --input teacher.psv --output leaf.psv --moved-mask moved.bits \
  --nnue "$SHOGI_DATA/nnue/model.nnue" --rescore
```

`ls_bucket=` が無い LayerStacks では `--ls-bucket-mode progresskpabs|progresskpabsq16|kingrank9` を指定します。
進行度方式は `--ls-progress-buckets` と（bucket 数 1 以外で）`--ls-progress-coeff` が必要です。
振り分けの数は 1 以上、格納数以下で学習時と同じ値にします。格納 9、振り分け 8 なら bucket 0〜7 を使います。
指定した数が格納数より少ない場合は、両方の数を警告に表示します。
`kingrank9` は格納数が 9 の場合だけ使えます。`--ls-progress-buckets` と `--ls-progress-coeff` はどちらも指定できません。
非 LayerStacks モデルや、ヘッダに `ls_bucket=` があるモデルでは振り分けの 3 引数をすべて省略します。
詳しくは [native routing の設定条件](nnue-routing.md#起動時の設定条件) を参照してください。

## 変更行のマスクの読み方

`--moved-mask` のバイト `j` の bit `k`（LSB が bit 0）は、レコード `j * 8 + k` に対応します。
レコードの先頭 32 バイト（packed SFEN）が変わった行だけが bit 1 です。サイズは `ceil(対象行数 / 8)` バイトで、
末尾の未使用 bit は 0、対象が 0 行なら空です。

| 実行方法 | bit が対応する行 | スキップとエラー |
|---|---|---|
| `--output` を省略 | 入力 PSV の物理レコード番号 | `--skip-in-check` は指定不可。処理エラーでは入力番号を表示して失敗 |
| `--output` を指定 | 出力 PSV のレコード番号 | スキップ行と処理エラー行は PSV と mask の両方から除外 |

`--limit N` は入力の先頭から最大 N 行を処理します。例えば 9 行以上の入力に
`--limit 9` を指定した場合、`--output` 省略時の mask は 9 bit を 2 バイトに収めます。
`--output` を省略して処理範囲内に 40 バイト未満の末尾レコードがある場合はエラーになります。`--output` があれば末尾の端数を捨てます。
王手局面は `--skip-in-check` を指定しない限り、元のレコードを保持し、対応する bit は 0 になります。
王手局面には静止探索をかけないので、mask は「王手でない局面のうち、静止探索が駒を取る手などで読み進めた局面」を示します。王手局面も除きたいときは、学習器側の王手局面の除外と組み合わせます。
完了時に変更件数と、正常処理した行に占める割合を表示します。`--output` を指定して正常処理が 0 件だった場合は、変更件数だけを表示します。

## 変更行の末端局面と入力番号

`--moved-leaf` と `--moved-leaf-index` はペアで指定します。`--output` の指定にかかわらず、
レコードの先頭 32 バイト（packed SFEN）が変わった行について、前者に 40 バイトの末端 PSV、後者に 0 始まりの物理入力レコード番号
（8 バイトの little-endian unsigned integer）を入力順で 1 件ずつ書きます。
`--skip-in-check` や処理エラーで行を除外しても index の番号は詰まりません。
チャンク単位で処理し、スレッド数を変えても各出力の内容と順序は一致します。

末端 PSV は全件 PSV 出力の該当行と同じ内容です。全件 PSV では、王手でない行は PV が空でマスクが 0 でも、
第 2 評価値を格納するオフセット 34〜35 の 2 バイトが 0 になります。王手で元のレコードをそのまま出力した行は第 2 評価値も保持します。

末端 PSV の score は元の値を末端の手番に合わせて符号補正した値
（`--no-fix-stm-sign` で補正を無効化可能）、または `--rescore` の NNUE 評価値です。
手数には PV の長さを加えます（上限 65535）。葉局面へ変換したレコードの padding は bit 1（探索木標本）を保持します。
末端 PSV を学習に使う前に、末端局面に対して必要なラベルを付け直してください。

## 出力パスと既存ファイルの保護

入力 PSV、指定した `--nnue` と `--ls-progress-coeff` は読み取り専用資源として保護します。
その実行で係数を使用しない場合も、指定したファイルは存在する必要があります。
すべての出力とそれぞれの `<ファイル名>.tmp` を照合し、資源や互いに衝突する指定、
出力・一時ファイルへの symlink を拒否します。

各出力を一時ファイルへ書き込み、処理完了後に最終パスへ rename します。
処理を中止するエラーや公開前の Ctrl-C では一時ファイルを削除してエラー終了します。
複数出力の公開時は別の実行結果が混在しないよう、既存の mask・末端 PSV・index を先に削除します。
rename に失敗した場合は残りの一時ファイルを削除します。それまでに rename した出力は残します。
順次更新のため、公開時のエラーで上書き・削除済みの旧出力は復元できません。
入力と出力のパスは実行中に移動・変更しないでください。

抽出と書き戻しの例は [pack tools](pack_tools.md#preprocess_psv) を参照してください。

## ほかのプログラムから呼ぶ

GUI やスクリプトから呼ぶための `--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` は
[ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。

進みはレコード数です。停止要求は Ctrl-C と同じ扱いで、出力を確定せずに一時ファイルを消して終わります
（残るものはありません。終了コードは 1、状態ファイルの `outcome` は `stopped`）。
`--validate-only` は NNUE の重みを読まずに、引数どうしの関係・出力先・入力の大きさを確かめます。
`--nnue` を指定した場合は `--ls-bucket-mode` の値も検査し、ヘッダから判定できる格納数超過や振り分けの競合も検出します。重みや係数の内容は実行時に確かめます。
