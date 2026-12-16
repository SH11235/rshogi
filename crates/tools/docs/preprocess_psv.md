# preprocess_psv

PSV の局面を qsearch の PV 末端へ置換し、先頭 32 byte の packed SFEN が変わった行を記録できます。
`--input` は必須です。`--output` を省略する場合は `--moved-mask` が必要です。

```bash
cargo run --release -p tools --bin preprocess_psv -- \
  --input teacher.psv --moved-mask moved.bits \
  --moved-leaf moved.psv --moved-leaf-index moved.idx
```

入力のどの欄も指し手として解釈しません。オフセット 34–35 の 2 byte が第 2 評価値である
dual-label PSV も読み込めます。PV は盤面から探索し、入力ファイルは読み取り専用で開きます。

`--nnue` で評価モデルを指定し、省略時は駒得評価を使います。`--rescore` には `--nnue` が必要です。
`--fv-scale N` は qsearch と `--rescore` で使う NNUE の FV_SCALE です。既定の 0 は自動判定で、正の値で上書きするには `--nnue` が必要です。
`ls_bucket=` がない LayerStacks では `--ls-bucket-mode progresskpabs|progresskpabsq16|kingrank9` を指定します。
進行度方式は `--ls-progress-buckets` と（bucket 数 1 以外で）`--ls-progress-coeff` が必要です。
振り分けの数は 1 以上、格納数以下で学習時と同じ値にします。格納 9、振り分け 8 なら bucket 0〜7 を使います。
指定した数が格納数より少ない場合は、両方の数を警告に表示します。
ヘッダに `ls_bucket=` がある場合は振り分けの 3 引数をすべて省略します。
詳しくは [native routing の設定条件](nnue-routing.md#起動時の設定条件) を参照してください。

## moved mask の形式

`--moved-mask` の byte `j` の bit `k`（LSB が bit 0）は、レコード `j * 8 + k` に対応します。
packed SFEN が変わった行だけが bit 1 です。サイズは `ceil(対象行数 / 8)` byte で、
末尾の未使用 bit は 0、対象が 0 行なら空です。

| 実行方法 | bit が対応する行 | スキップとエラー |
|---|---|---|
| `--output` を省略 | 入力 PSV の物理レコード番号 | `--skip-in-check` は指定不可。処理エラーでは入力番号を表示して失敗 |
| `--output` を指定 | 出力 PSV のレコード番号 | スキップ行と処理エラー行は PSV と mask の両方から除外 |

`--limit N` は入力の先頭から最大 N 行を処理します。例えば 9 行以上の入力に
`--limit 9` を指定した場合、`--output` 省略時の mask は 9 bit を 2 byte に収めます。
`--output` を省略して処理範囲内に 40 byte 未満の末尾レコードがある場合はエラーになります。
王手局面は `--skip-in-check` を指定しない限り、元のレコードを保持し、対応する bit は 0 になります。
王手局面には静止探索をかけないので、mask は「王手でない局面のうち、静止探索が駒を取る手などで読み進めた局面」を示します。王手局面も除きたいときは、学習器側の王手局面の除外と組み合わせます。
完了時に変更件数と、正常処理した行に占める割合を表示します。

## 変更行の末端局面と入力番号

`--moved-leaf` と `--moved-leaf-index` はペアで指定します。`--output` の指定にかかわらず、
packed SFEN が変わった行について、前者に 40 byte の末端 PSV、後者に 0 始まりの物理入力レコード番号
（8 byte の little-endian unsigned integer）を入力順で 1 件ずつ書きます。
`--skip-in-check` や処理エラーで行を除外しても index の番号は詰まりません。
チャンク単位で処理し、スレッド数を変えても各出力の内容と順序は一致します。

末端 PSV は全件 PSV 出力の該当行と同じ内容です。オフセット 34–35 の 2 byte は 0 になるため、
dual-label の第 2 評価値は引き継ぎません。score は元の値を末端の手番に合わせて符号補正した値
（`--no-fix-stm-sign` で補正を無効化可能）、または `--rescore` の NNUE 評価値です。
葉局面へ変換したレコードの padding は bit 1（探索木標本）を保持します。
末端 PSV を学習に使う前に、末端局面に対して必要なラベルを付け直してください。

## 出力パスと既存ファイルの保護

入力 PSV、指定した `--nnue` と `--ls-progress-coeff` は読み取り専用資源として保護します。
その実行で係数を使用しない場合も、指定したファイルは存在する必要があります。
すべての出力とそれぞれの `<ファイル名>.tmp` を照合し、資源や互いに衝突する指定、
出力・一時ファイルへの symlink を拒否します。

各出力を一時ファイルへ書き込み、処理完了後に最終パスへ rename します。
処理エラーや公開前の Ctrl-C では一時ファイルを削除してエラー終了します。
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
`--validate-only` は NNUE の重みを読まずに、引数どうしの関係・出力先・入力の大きさ・`--ls-bucket-mode` の値を
確かめます。ヘッダから判定できる格納数超過や振り分けの競合も検出します。重みや係数の内容は実行時に確かめます。
