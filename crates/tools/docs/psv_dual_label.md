# psv_dual_label — PSV に 2 種類の評価値をまとめて検証する

通常 PSV の評価値を別ファイル（sidecar）に取り出し、複数モデルの値を勝率で平均したり、元の評価値と DL の評価値を 1 行にまとめたりします。dual-label PSV にすると、重複除去やシャッフルの後も 2 つの評価値と入玉の判定ビットが同じ 40 バイトのレコードに残ります。

## クイックスタート

通常 PSV と同じ順に並んだ DL の評価値 `dl.i16` と入玉の判定 `entered.bits` を用意し、埋め込んでから検証します。

```bash
cargo build --release -p tools --bin psv_dual_label
dir="$SHOGI_DATA/teachers"
./target/release/psv_dual_label embed \
  --base "$dir/base.psv" --scores "$dir/dl.i16" \
  --mask "$dir/entered.bits" --out "$dir/dual.psv"
./target/release/psv_dual_label validate --dual "$dir/dual.psv"
```

**元の着手と padding は復元できません。** 通常 PSV は別に残し、dual-label PSV は専用の読み手に渡してください。[psv_to_dl_rows](psv_to_dl_rows.md) では `--score-label dual-gated` などを指定します。

## オプション

### dump-scores

| オプション | デフォルト | 説明 |
|---|---|---|
| `--base PATH` | 必須 | 通常 PSV |
| `--out-scores PATH` | 必須 | 元の評価値の保存先（i16、リトルエンディアン） |

### mean-scores

| オプション | デフォルト | 説明 |
|---|---|---|
| `--scores PATH` | 必須 | 同じ行数の評価値ファイル。1 本ずつ繰り返し指定する（2 本以上） |
| `--scale X` | `600` | 評価値と勝率の換算係数（正の有限値） |
| `--out-scores PATH` | 必須 | 平均した勝率に対応する評価値の保存先 |

### embed

| オプション | デフォルト | 説明 |
|---|---|---|
| `--base PATH` | 必須 | 元の評価値を持つ通常 PSV（1 件以上） |
| `--scores PATH` | 必須 | 同じ行順の DL の評価値 |
| `--mask PATH` | 必須 | 同じ行順の入玉の判定ビット |
| `--out PATH` | 必須 | dual-label PSV の保存先 |

### extract

| オプション | デフォルト | 説明 |
|---|---|---|
| `--dual PATH` | 必須 | dual-label PSV（1 件以上） |
| `--out-base PATH` | — | 通常 PSV の保存先。3 つの出力のうち 1 つ以上が必要 |
| `--out-scores PATH` | — | DL の評価値の保存先 |
| `--out-mask PATH` | — | 入玉の判定ビットの保存先 |

### validate

| オプション | デフォルト | 説明 |
|---|---|---|
| `--dual PATH` | 必須 | 検証する dual-label PSV（1 件以上） |
| `--sample N` | — | 局面を復号する件数の上限（1 以上）。省略時は全件 |
| `--dl-abs-max N` | `32000` | DL の評価値の絶対値に許す上限（非負整数） |
| `--max-move-like-frac X` | `0.05` | DL の評価値が合法手に見える行の割合の上限（0〜1 の有限値） |

## レコード形式

通常 PSV と同じく 1 レコードは 40 バイト固定長で、整数はリトルエンディアンです。

| offset | 通常 PSV | dual-label PSV |
|---|---|---|
| 0-31 | packed sfen | 同じ |
| 32-33 | score (i16 LE) | **base score** |
| 34-35 | move16 | **DL score (i16 LE)** |
| 36-37 | gamePly | 同じ |
| 38 | game_result | 同じ |
| 39 | padding（生成系によっては非ゼロ） | **bit0 = entered gate bit** (1 = 学習側で base を温存)、**bit1-7 は必ず 0** |

入力ファイルは、通常 PSV の行数 `records` に合わせます。

- `dl.i16` は 1 行につきリトルエンディアンの i16 を 1 個並べます。サイズはちょうど `records × 2` バイトです。
- `entered.bits` は下位ビットから順に詰めます（LSB-first）。バイト `j` のビット `k` が行 `j * 8 + k` に対応し、値が 1 なら入玉です。サイズはちょうど `ceil(records / 8)` バイトで、最終バイトの未使用ビットは 0 にします。

学習側の `all` では全レコードの DL score を使います。`gated` では
entered gate bit が 1 のレコードだけ base score を温存し、それ以外は DL score を使います。
offset 34-35 は dual-label PSV では指し手ではないため、通常 PSV として読ませてはいけません。

## 通常 PSV の score を退避する

```bash
cargo run -p tools --release --bin psv_dual_label -- dump-scores \
  --base plain.psv \
  --out-scores dl.i16
```

通常 PSV の各 40 byte レコードから score 列 (offset 32-33) を little-endian の 2 byte の
まま入力順に転記します。出力サイズは `records × 2 byte` です。局面の decode は行いません。
空の通常 PSV も受理し、空の sidecar を生成します。

`extract --out-scores` は dual-label PSV の DL score 列 (offset 34-35、通常 PSV の move16
列) を抽出する別の操作です。通常 PSV の score 列を退避するときは `dump-scores` を使います。

## 複数の score sidecar を勝率で平均する

```bash
cargo run -p tools --release --bin psv_dual_label -- mean-scores \
  --scores model1.i16 \
  --scores model2.i16 \
  --scale 600 \
  --out-scores mean.i16
```

同じ PSV に別々のモデルで付けた score sidecar (行対応の i16 LE × records) を 2 本以上読み、行ごとに
各 score を勝率 `sigmoid(score / scale)` に直して平均し、`scale × logit(平均)` を四捨五入した i16 を書きます。
cp のまま平均すると、片方が大差を付けた行でその値に引っ張られます。勝率で平均すると、各モデルの勝率の平均に
対応する score になります。

- `--scale` (既定 600) は sidecar を作ったときの換算と同じ値にします。`rescore_psv` の ONNX 推論は
  `--onnx-eval-scale` (既定 600) で勝率を score に直しているので、同じ値なら各モデルの勝率 (clamp・clip の後) の平均に戻ります。
- 全入力が同じ値の行はその値のままです。結果は ±32767 に収めます (-32768 も -32767 にします)。
- 入力の大きさは 2 byte の倍数で、全入力の行数が一致しなければ書き出し前にエラーになります。
  通常 PSV の score は `dump-scores` で sidecar にしてから渡します。出力は学習側で score を差し替える入力
  や `embed` の `--scores` に使えます。
- 空の入力 (0 行) は空の出力になります。262,144 行ずつ読み、まとめて読んだ分を並列に計算します (スレッド数は `RAYON_NUM_THREADS` で絞れます)。

## NNUE の静的評価から蒸留用の sidecar を作る

同じ dual-label PSV を [rescore_psv](rescore_psv.md) の内蔵 NNUE 静的評価
（`--nnue ... --out-scores`）で読み、行順を保った評価値の sidecar を作ります。
モデルに合う build・routing と、元の教師と同じ評価値の単位を使います。

```bash
psv_dual_label distill-scores \
  --dual teacher.dual.psv --teacher-scores rescore/teacher.dual.psv.scores.i16 \
  --teacher-weight 0.25 --scale 600 --entered keep-original \
  --out-scores distilled.i16
```

元の評価値は、bit 0 が立つ入玉の行で offset 32–33、それ以外で offset 34–35 から取ります
（gated と同じ選択）。`--entered keep-original` は入玉の行に元の評価値をそのまま出力します。
`--entered blend` では入玉の行でも指定した比率で混ぜます。`--teacher-weight 1` は混合対象の
行をすべて NNUE の評価値に替え、`0` は元の評価値を出力します。
中間の重みでは両方の値を `sigmoid(score / scale)` で勝率に直し、指定した重みで混ぜ、
`scale × logit(混合勝率)` を i16 に丸めます。学習の sigmoid loss と同じ scale を指定します。

tatara には元の PSV を `--data teacher.dual.psv`、結果を `--score-override distilled.i16`
として渡します。元のラベルの選択と入玉の扱いは書き出した値に反映されています。
入力と sidecar は同じ行順の組で使い、作成中に入力を変更しないでください。
行数が違う場合や padding の予約ビットが立つ場合はエラーになります。入力と出力は
ストリーミングで処理し、最終出力を確定するまで出力先と同じディレクトリの一時ファイルに書きます。

## 埋め込みの結果を確認する

base のサイズ、sidecar の厳密なサイズ、mask 最終 byte の未使用 bit を出力作成前に検査します。
base の move16 は DL score、padding は entered gate bit（bit0 のみ）で上書きされます。
生成系によっては base の padding が非ゼロの場合がありますが、embed は拒否せず上書きします。
非ゼロ move16 と非ゼロ padding を上書きした件数は、それぞれ
`overwritten_nonzero_move16` と `overwritten_nonzero_padding` として表示されます。

## 必要な列を取り出す

```bash
cargo run -p tools --release --bin psv_dual_label -- extract \
  --dual dual.psv \
  --out-base restored.psv \
  --out-scores restored.i16 \
  --out-mask restored.bits
```

出力は一つ以上を指定し、不要なものは省けます。1 回の走査で同時生成します。
`--out-base` は move16 と padding を 0 に戻し、base score と他フィールドを保持します。
`--out-mask` の最終 byte の未使用 bit は常に 0 です。reserved bit (padding bit1-7) が
立っている入力は行番号付きで拒否します。
mask は入力順に bit を詰め、チャンク境界に padding を挟みません。末尾の部分 byte と
flush が正常に完了した後で、ディスクに同期し、サイズを検査して出力を確定します。

`embed` に渡した base の move16 と padding が全行 0 なら、続けて `extract` した
3 ファイルは元の入力とビット単位で一致します。

## 入玉の判定と着手の混入を検査する

```bash
cargo run -p tools --release --bin psv_dual_label -- validate \
  --dual dual.psv

# 局面 decode を決定的な等間隔 100 万件に限定
cargo run -p tools --release --bin psv_dual_label -- validate \
  --dual dual.psv --sample 1000000
```

次を検証し、一つでも違反があれば非ゼロで終了します。走査を終えると、検査の成否にかかわらず統計を標準出力に出します。空の入力や検査対象の局面の復号失敗もエラーです。

- ファイルサイズが 40 byte の倍数で、padding bit1-7 が全行で 0 です。
- entered gate bit が packed sfen 由来の判定と一致します。入玉の条件は
  「先手玉 rank ≤ 2 または後手玉 rank ≥ 6」です（0 始まり）。
- DL score の絶対値が `--dl-abs-max`（既定 32000）以下です。
- DL score の 16 bit を通常 PSV の move16 と解釈したとき、局面の合法手になる割合が
  `--max-move-like-frac`（既定 0.05）以下です。0 を指定すると move-like 行を 1 行も許容しません。

`--sample N` は先頭から等間隔に毎回同じ最大 N 件を選び、入玉の判定と合法手に見えるかの検査だけをその範囲に限ります。サイズ、予約ビット、DL の評価値の範囲は常に全件を検査します。

## メモリと出力の確定

どの操作も一定件数ずつ処理するので、ピークメモリは入力件数に依存しません。入力と同じファイル（ハードリンクを含む）やシンボリックリンクを出力に指定すると、書き込む前に拒否します。`extract` の複数の出力にも同じファイルは使えません。空の入力は `dump-scores` と `mean-scores` では使えますが、`embed`・`extract`・`validate` ではエラーです。

- ファイルを作る 4 つの操作は、同じディレクトリの `<出力名>.partial` に書きます。すべての検査・ディスクへの同期（fsync）・出力サイズの照合を終えてから最終名に変更します。Unix では電源断に備えて親ディレクトリも同期します。
- 確定前のエラーでは既存の最終ファイルを変えず、一時ファイルを消します。
- 複数の出力で途中の名前変更に失敗すると、確定済みのファイルは残り、未確定の一時ファイルだけを消します。エラーには確定済みと未確定の両方のパスが出ます。
