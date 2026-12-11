# psv_to_dl_rows

シャッフル済みの PSV を順に読み、手番側の DL 学習行を標準出力へ流します。
局面は `stm-tokens-v1` で符号化します。既定は価値専用で、`--model` を指定すると ONNX の方策教師を付けます。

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
入出力と局面の作業領域は、価値専用では固定サイズ、方策付きでは読み込み行数と推論バッチ幅に応じたサイズです。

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

## ONNX の方策教師と HCPE3 の保存

```bash
cargo build -p tools --no-default-features --features dlshogi-onnx --release --bin psv_to_dl_rows

target/release/psv_to_dl_rows --score-label single \
  --model "$SHOGI_DATA/nnue/default.onnx" \
  --route "entered:one=$SHOGI_DATA/nnue/entered.onnx" \
  --batch-size 256 --read-rows 1024 \
  --dump-hcpe3 "$SHOGI_DATA/teachers/labeled.hcpe3" \
  "$SHOGI_DATA/teachers/shuffled.psv" | consumer
```

モデル指定、ルートの優先順、上位手の選び方と訪問数への換算は
[psv_to_hcpe3_policy](psv_to_hcpe3_policy.md) と共通です。推論の価値出力は使わず、各行の価値は PSV から上式で計算します。
合法手がない行は価値専用として流し、HCPE3 からは除外します。

`--dump-hcpe3` は通常ファイルの PSV を 1 個指定した場合に使えます。`--start-record` から末尾までを保存し、
対応するメタデータ `<出力名>.hcpe3.json` に `start_row`、`rows`（保存件数）、`skipped_no_legal_moves` を記録します。
両ファイルの出力先はあらかじめ作ったディレクトリに置いてください。既存ファイルがある場合はエラーになります。
完成したダンプは [HCPE3 学習用 manifest](psv_to_hcpe3_policy.md#dl-学習用マニフェスト) のアーカイブとして再利用できます。
価値の重みと換算係数は、元の学習と同じ値を HCPE3 学習用 manifest に指定してください。

直接実行では入力範囲を最後まで出力し、標準出力の flush に成功してから保存を確定します。
パイプの読み手が先読みを制御する場合は、`--confirm-dump` を付け、全行を受け取ってから標準入力に 1 バイト `0x01` を送ります。
学習ストリームはこの方式で確認します。両ファイルの公開が完了すると、ツールはモデルを解放する前に標準出力へ 1 バイト `0x01` を書き、flush します。
学習側は通知を受け取ってから encoder の終了を最大 60 秒待ちます。公開を待つ時間に上限はないため、ストレージの応答待ちなどで encoder が生きたまま停止すると、学習もその場で待ち続けます。
確定前は出力先と同じディレクトリに `.partial-…` 名で書き込みます。学習側の通常の早期終了を含め、途中で停止するとこの名前の一時ファイルが残ることがあります。
メタデータを先に公開し、最後に HCPE3 を完成名で公開します。公開中に強制停止した場合は JSON だけが残ることがあります。

### GPU メモリ

`--gpu-id` は学習と同じ可視デバイス番号を指定します（既定は 0、負値で CPU）。
既定の推論バッチの上限は 256 局面です。`--read-rows`（既定はその 4 倍）はモデル別に振り分ける前に CPU 側でまとめて読む行数です。
出現率の低いルートのバッチが小さすぎる場合は `--read-rows` を増やすと、GPU の最大推論幅を保ったままバッチをまとめられます。

子プロセスは異なるモデルごとに 1 セッションを保持します。CUDA EP のアリーナ上限と TensorRT ビルダーのワークスペース上限は既定では指定しません。
ピーク VRAM はモデル・精度・バッチ形状に依存します。CUDA コンテキスト、アリーナ外の割り当て、TensorRT のエンジンと実行時メモリも含め、実際に使う構成で測ってください。
`--cuda-arena-mib` はセッションごとの上限です。収まらない場合は `--batch-size` を下げます。
`--tensorrt` を指定した場合は `--tensorrt-workspace-mib` でビルダーの上限を指定できます。
`--tensorrt-cache` で準備済みのエンジンを再利用できます。ワークスペース上限の設定ごとにエンジンの保存先が分かれます。

## バイナリ出力

価値専用では、先頭 8 バイトは ASCII の `RSDLPS01`。以降は固定 100 バイトの行が EOF まで続きます。

| 行内 offset | 内容 |
|---|---|
| 0–95 | `stm-tokens-v1` の 96 個の u8 |
| 96–99 | 価値目標の little-endian f32 |

対局境界はありません。正常終了まで、入力の各行に出力の 1 行が対応します。
EOF 位置や再開位置は PSV の 40 バイト固定長から求めます。

方策付きでは先頭 8 バイトが `RSDLPS02` に変わり、各行の上記 100 バイトに次の little-endian u16 が続きます。

| 順番 | 内容 |
|---|---|
| 1 | 実着手のラベル |
| 2 | 合法手数 |
| 3 | 訪問数を持つ候補手数 |
| 4 | 合法手ラベル列 |
| 5 | 候補手の (ラベル, 訪問数) の列 |

合法手がない行は最初の 3 項目が 0 で、ラベル列は空です。合法手と候補手の順序は `hcpe3_to_dl_rows` と共通です。

`--with-ply` を付けると、各行の価値目標の直後 (offset 100–101) に PSV の手数 (`game_ply`) を
little-endian u16 で足します。先頭 8 バイトは価値専用で `RSDLPS03`、方策付きで `RSDLPS04` になり、
方策の項目はその後ろに続きます。学習側 (python/rshogi-dl の PSV ストリーム) は常に `--with-ply` を
付けて起動するので、このオプションを持たない古い binary とは組めません。学習の前に再 build してください
(読み取り側は `RSDLPS01`・`RSDLPS02` の行も受け付けます)。
