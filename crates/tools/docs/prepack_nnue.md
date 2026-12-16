# prepack_nnue — LayerStacks の重みを共有読み込み用に展開

LayerStacks の `.bin` から Feature Transformer（FT）を事前に展開し、FT・PSQT・Threat・全結合層（FC）の重みを 64 バイト境界にそろえた読み取り専用の配列として保存します。元のファイルは変更しません。

## クイックスタート

```bash
cargo run --release -p tools --no-default-features --features prepacked-nnue --bin prepack_nnue -- \
  --input "$SHOGI_DATA/nnue/model.bin" --output "$SHOGI_DATA/nnue/model.packed"
```

上の例は universal edition 用です。固定 edition では `--fc-layout native` を付け、変換ツールとエンジンの命令セット（ISA）の設定をそろえてください。変換中は入力を変更しないでください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | SplitSkip 形式の LayerStacks `.bin`（最大 64 bucket、PSQT 付きは最大 32）。DenseConcat は対象外 |
| `--output PATH` | 必須 | 新しいコンテナの保存先。既存ファイルは上書きできない |
| `--fc-layout LAYOUT` | `row-major` | FC の配置。universal edition は `row-major`、固定 edition は `native` |

## エンジンで読み込む

DenseConcat 用の固定 edition では `prepacked-nnue` を併用できません。

変換が終わると標準出力に保存先が出ます。エンジンにも edition に合わせた feature と `prepacked-nnue` を指定してビルドし、USI の `EvalFile` に保存先を指定します。通常の `.bin` も読み込めます。対応する次元、FT、PSQT、Threat profile は読み込み先の edition で決まります。

コンテナには各層の形状と配置 ID、元ファイルの SHA-256、コンテナのチェックサムを保存します。`SPSA_NET_*` で係数を調整するときは、変更するテンソルだけをプロセス専用の配列にコピーするので、共有ファイルは変わりません。

## メモリと速度

変換時は固定長のバッファで FT を展開します。展開後のファイルは圧縮した `.bin` より大きくなります。起動時間と探索速度への効果はモデル、ストレージ、プロセス数で変わるため、実際の利用条件で比べてください。

- Windows では同じファイルを読み取り専用でマップし、複数のプロセスで重みを共有できます。AVX2 または AVX-512F/BW ビルドで駒 FT の全係数が `[-127, 127]` に収まる場合、駒 FT はプロセスごとの int8 配列に展開します。
- ほかの OS では整列した所有配列へ読み込みます。読み込み中はファイルを変更しないでください。Linux では駒 FT を int8 にした場合も展開後のバイト列を共有メモリに置けます。

## Windows で稼働中に差し替える

使用中のファイルへの書き込みと切り詰めは拒否されますが、名前変更と削除はできます。新しいコンテナを別名で作り、`rename` で既存のパスを置き換えるか、使用中のファイルを別名に移してから新しいファイルを置きます。読み込み済みのバイト列は変わらず、検証済みの SHA-256 も有効です。

新しいモデルは次の読み込みから有効です。エンジンの再起動や `EvalFile` の再設定に加え、**`SPSA_NET_*` の係数変更でも同じパスを開き直します**。セッションの途中でモデルを替えたくないときは別のパスに置いてください。

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| 変換に失敗した | 未完成のファイルが残る場合がある。別の出力先を指定するか、未完成と確認してから削除する |
| 形状や配置 ID が合わず読み込めない | モデルと edition を確認する。固定 edition で ISA 設定が違う場合はエンジンと同じ設定で変換ツールを再ビルドし、変換し直す |
