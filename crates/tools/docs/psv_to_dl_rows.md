# psv_to_dl_rows

シャッフル済みの PSV を順に読み、手番側の価値専用 DL 学習行を標準出力へ流します。
局面は既存の `stm-tokens-v1` encoder で符号化します。方策と合法手ラベルは生成しません。

```bash
cargo build -p tools --no-default-features --release --bin psv_to_dl_rows

target/release/psv_to_dl_rows --score-label single \
  "$SHOGI_DATA/teachers/first.psv" "$SHOGI_DATA/teachers/second.psv" | consumer
```

複数の PSV は指定順につなぎます。入力の `-` は標準入力で、一度だけ指定できます。
`--start-record N` は最初のファイルの 0 始まりの行番号です。
`N × 40` バイトへ seek し、それ以降のファイルは先頭から読みます。
標準入力には開始位置を指定できません。局面の復号エラー、盤上と持駒の在庫上限超過、範囲外の勝敗、
40 バイトに満たない末尾は入力名と行番号を示してエラー終了します。盤上駒や手駒の符号が 256 ビットを
超える行は拒否し、正規の駒箱パディングは読み捨てます。受信側は標準出力に加えて終了コードを確認してください。
入出力と局面の作業領域は固定サイズで、入力全体をメモリに置きません。

## ラベルと勝率

| `--score-label`（必須） | 使う評価値 |
|---|---|
| `single` | 単一ラベル PSV の score |
| `dual-base` | dual-label PSV の base score |
| `dual-dl` | dual-label PSV の DL score |
| `dual-gated` | gate bit が 1 なら base score、0 なら DL score |

通常 PSV と [dual-label PSV](psv_dual_label.md) は同じ行幅です。由来に応じて指定してください。
dual-label を選ぶと、予約ビットが非ゼロの行を拒否します。

`--value-eval-weight`（0〜1、既定 1）を `w`、`--value-eval-scale`（正の有限値、既定 `1/600`）を
`scale` とすると、目標は `(1 - w) × z + w × sigmoid(score × scale)` です。
score と game_result はともに現在の手番側視点で、`z` は勝ち 1、引き分け 0.5、負け 0 です。
game_result を持たない探索木標本なども 0 で保存され、引き分けと区別できないので `w=1` で使ってください。

既定の `1/600` は、DL の勝率から評価値を作る既存の換算 `cp = 600 × logit(p)` の逆です。
PSV の NNUE score に対する初期設定として使い、600 cp を約 0.731 に写します。
教師を作ったモデルや評価値の倍率に合わせて係数を指定してください。
`dual-gated` は base score と DL score に同じ `--value-eval-scale` を使うため、ラベル間で尺度が異なると入玉行の換算がずれます。
HCPE3 の `0.0013226` は HCPE3 評価値の換算係数です。

## バイナリ出力

先頭 8 バイトは ASCII の `RSDLPS01`。以降は固定 100 バイトの行が EOF まで続きます。

| 行内 offset | 内容 |
|---|---|
| 0–95 | `stm-tokens-v1` の 96 個の u8 |
| 96–99 | 価値目標の little-endian f32 |

対局境界はありません。正常終了まで、入力の各行に出力の 1 行が対応します。
EOF 位置や再開位置は PSV の 40 バイト固定長から求めます。
