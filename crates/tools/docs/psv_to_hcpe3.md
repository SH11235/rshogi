# psv_to_hcpe3 — PSV を学習用 HCPE3 または検証用 HCPE に変換する

やねうら王形式の PackedSfenValue（PSV、1 件 40 バイト）を順に読み、dlshogi の `train.py` で使うデータに変換します。実着手に確率をすべて割り当てます。ONNX の方策候補も保存する場合は [psv_to_hcpe3_policy](psv_to_hcpe3_policy.md) を使います。

## クイックスタート

```bash
dir="$SHOGI_DATA/teachers"
# PSV → HCPE3（学習データ用、既定）
cargo run -p tools --release --bin psv_to_hcpe3 -- \
  --input "$dir/data.psv" --output "$dir/train.hcpe3"

# PSV → HCPE（検証データ用、38 バイト）
cargo run -p tools --release --bin psv_to_hcpe3 -- \
  --input "$dir/data.psv" --output "$dir/val.hcpe" --format hcpe

# 先頭 300 万件だけ変換し全コアを使う
cargo run -p tools --release --bin psv_to_hcpe3 -- \
  --input "$dir/data.psv" --output "$dir/head.hcpe3" --limit 3000000 --threads 0
```

- 入力には PSV 形式の `move16` が要ります。`move16=0` の行はどちらの形式でも飛ばします。
- 出力先に既存の通常ファイルがあると、変換完了時に置き換えます。途中経過は `<出力名>.partial` で確認できます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `-o`、`--output PATH` | 必須 | 出力ファイル。入力と同じ実体やシンボリックリンクは不可 |
| `--format TYPE` | `hcpe3` | 学習用の `hcpe3` または検証用の `hcpe` |
| `--limit N` | `0` | 処理する入力件数の上限（0 は無制限） |
| `--threads N` | `0` | スレッド数（0 は全コア） |
| `--chunk N` | `200000` | 一度に読み込む件数（1 以上） |
| `--evalfix-a X` | — | 学習側の評価値の尺度に合わせる係数（正の有限値）。省くと元の score を使う |
| `-v`、`--verbose` | off | 変換できなかったレコードをその都度表示する |

## 入力の着手形式を確かめる

入力の move16 は PSV 形式 （形式 A、bit14 が駒打ち、bit15 が成り） が前提です。
変換前に先頭の最大 10 万レコードを検査し、旧リポジトリ形式 (B) または hcpe 形式 (C) の
確定シグネチャがあれば停止します。B 形式の既存 PSV は `migrate_psv_move16` で移行してください。

`move16=0` は有効な着手を持たないレコードを表します。宣言勝ち終端のほか、局面置換によって
元の指し手が無効になった既存 PSV でも使われます。one-hot policy や hcpe の `bestMove16` を
構成できないため、このツールは hcpe3 / hcpe のどちらでも該当レコードをスキップし、破損
レコードとは分けて `有効な着手を持たないレコードをスキップ: N レコード (move16=0)` と
サマリ表示します。
着手なしを有効な候補手として出力すると replay と policy の規約を破るため、value だけを残す
独自表現には変換しません。

## 評価値の尺度を合わせる

`--evalfix-a <a>` を指定すると、各レコードの `eval` を
`round_ties_even(score × (756.0864962951762 / a))` で焼き込み、`±32767` でクランプして
書き出します（丸めは python `round` 互換の round-half-even）。`756.0864962951762` は
焼き込みに使う固定の換算係数 `1/0.0013226` で、`a` は学習側の eval スケールに合わせる係数です。
python 参照実装 `psv_to_hcpe_flat.py --evalfix_a` と **bit 一致**します。未指定時は生 score を
無加工で書きます。`hcpe3` / `hcpe` どちらの形式の `eval` にも適用されます。

```bash
# eval をスケール a=1141.38 で焼き込んで hcpe へ変換
cargo run -p tools --release --bin psv_to_hcpe3 -- \
  --input "$SHOGI_DATA/teachers/data.psv" --output "$SHOGI_DATA/teachers/val_ef.hcpe" --format hcpe --evalfix-a 1141.381354386831
```

## 出力形式

多バイトの整数はリトルエンディアンです。通常の着手レコードは cshogi を使う `psv_to_hcpe3.py` と dlshogi の `psv_to_hcpe.py` の出力にバイト単位で一致します。

局面の盤面は cshogi `Board.to_hcp` 互換の HuffmanCodedPos（32 バイト）で表現します。
指し手は hcpe 形式の move16 へ変換します。PSV の move16 は
**bit14=駒打ちフラグ（from フィールド=駒種, 歩=1..金=7）・bit15=成りフラグ**で、
これを hcpe 形式（駒打ち `from = 81 + (駒種 - 1)`、成り `bit14`）へ意味的に復号します
（参照実装 cshogi `move16_from_psv` と一致）。勝敗は手番側視点 ±1/0 を
`0:DRAW / 1:BLACK_WIN / 2:WHITE_WIN` に変換します。

### hcpe3（既定、このツールの出力は 1 対局 46 バイト）

HCPE3 自体は可変長です。ここでは 1 局面を実着手 1 手、候補手 1 手、訪問数 1 の対局として書きます。

| フィールド | バイト | 値 |
|---|---|---|
| `hcp` | 32 | HuffmanCodedPos |
| `moveNum` | 2 (u16) | `1` |
| `result` | 1 (u8) | 勝敗（0/1/2） |
| `opponent` | 1 (u8) | `0` |
| `selectedMove16` | 2 (u16) | best move（cshogi move16） |
| `eval` | 2 (i16) | PSV 評価値（`--evalfix-a` 指定時は焼き込み値） |
| `candidateNum` | 2 (u16) | `1` |
| `move16` | 2 (u16) | `selectedMove16` と同値 |
| `visitNum` | 2 (u16) | `1` |

### hcpe（38 バイト/レコード）

[38 バイトの HCPE](hcpe-format.md) は dlshogi の `train.py` が `test_data`（検証データ）として読む形式です。

| フィールド | バイト | 値 |
|---|---|---|
| `hcp` | 32 | HuffmanCodedPos |
| `eval` | 2 (i16) | PSV 評価値（`--evalfix-a` 指定時は焼き込み値） |
| `bestMove16` | 2 (u16) | best move（cshogi move16） |
| `gameResult` | 1 (u8) | 勝敗（0/1/2） |
| `dummy` | 1 (u8) | `0` |

## 進み具合とメモリ

端末では進捗バーを表示し、バックグラウンド実行やリダイレクト時は数秒ごとに処理件数・毎秒の件数（rec/s）・残り時間（ETA）を表示します。

数千万〜億局面でも `--chunk` 件ずつ並列に変換し、入力順に書きます。入出力データの目安は `--chunk × (40 + 46) バイト` で、ピークメモリは総入力件数に依存しません。スレッド数やチャンクの区切りが違っても出力はビット単位で一致します。着手の無い行を飛ばしてもメモリの上限や出力順は変わりません。

## うまくいかないとき

- 不正な勝敗や変換できない着手など、壊れたレコードは飛ばしてエラー件数に数えます。末尾の 40 バイト未満の端数は EOF まで読んだ場合に 1 件と数え、`--limit` で打ち切った場合は数えません。正常な行の出力は変わりません。
- 最終パスを新しく作る場合、実行中はまだファイルがありません。正常完了時だけ一時ファイルの名前を変更します。Ctrl+C による中断を検知すると一時ファイルの削除を試み、出力を確定せずに成功終了します。終了コードに加えて完了表示も確認してください。
- `<出力名>.partial` は排他的に新規作成します。既存の途中ファイルがある場合は変換を開始せず、入力・既存出力・途中ファイルを保持してエラー終了します。再実行前に、そのファイルの内容と他の変換が使用中でないことを確認し、移動または削除してください。I/O エラーや強制終了では `.partial` が残ることがあります。この場合も次回実行時には拒否します。出力と途中ファイルが入力と同じ実体（hardlink を含む）の場合や、symlink の場合も拒否します。
