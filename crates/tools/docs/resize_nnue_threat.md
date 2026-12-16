# resize_nnue_threat — LayerStacks の Threat 幅を縮める

Threat の各行を指定した幅に縮め、駒 FT・PSQT・全 bucket の全結合層（FC）の係数を保った新しい `.bin` を作ります。

## クイックスタート

```bash
cargo run -p tools --no-default-features --bin resize_nnue_threat -- \
  --nnue "$SHOGI_DATA/nnue/1536x15x64-threat-full.bin" \
  --width 256 --output "$SHOGI_DATA/nnue/threat256.bin"
```

入力には Threat 付きの SplitSkip 形式の LayerStacks モデル（標準 `.bin`）を使います。DenseConcat 形式のモデルや事前展開したコンテナは使えません。FT と後段の係数を保っても幅を縮めると評価値と探索木が変わります。未学習の変換モデルは速度試験に使ってください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | 必須 | 入力モデル |
| `--width T` | `512` | 出力の Threat 幅。128 の正の倍数で、入力の Threat 幅以下 |
| `--seed N` | — | Threat だけを −4〜4 の一様な整数乱数で置き換える seed |
| `--output PATH` | 必須 | 新しいモデルの保存先。入力や既存ファイルは上書きできない |

## 列の選び方

`--seed` を省くと各行の前半と後半から先頭 T/2 列ずつを残します。`--seed 42` のように指定すると、同じ入力・幅・seed で乱数化した出力が一致します。入力全体をメモリに置かず、配置を調べてから行ごとに変換します。変換用バッファは元の Threat 1 行分です。

## 変換したモデルを読み込む

FT 幅、後段の寸法、Threat 幅が合う edition を選びます。全幅なら同じ寸法の `threat`、`edition-universal` では全幅の profile 0 に対応します。部分幅の組み合わせと正式な edition 名は [ビルドガイド](../../../docs/build.md) も参照してください。

| Threat 幅 | edition の末尾 | 寸法 |
|---|---|---|
| 256 | `threat256` | 1536x15x64 |
| 512 | `threat512` | 1024x15x64、1536x15x32、1536x15x64、2304x15x64 |
| 768 | `threat768` | 1024x15x64、1536x15x64、2304x15x64 |

別途用意した DenseConcat モデルを読み込む場合は、[DenseConcat 用の edition 一覧](../../../docs/build.md#layerstacks-denseconcat)を参照してください。

```bash
cargo run -q -p xtask -- build \
  --edition layerstacks-halfka_hm_merged-1536x15x64-threat256 \
  --features use-lazy-evaluate --profile production
```

PSQT 付きモデル用のエンジンは、`cargo build` で edition と `nnue-psqt` を指定します。`xtask build` の追加 feature では `nnue-psqt` は edition の構成要素として拒否されます。

```bash
cargo build -p rshogi-usi --no-default-features --profile production \
  --features edition-layerstacks-halfka_hm_merged-1536x15x64-threat256,nnue-psqt,use-lazy-evaluate
```

## ファイル形式

- version は入力を保持します。`0x7af32f20` は bucket 数 9 固定、`0x7af32f21` は architecture 文字列直後の little-endian u32 に bucket 数を持ちます。
- 先頭は little-endian u32 の version、network hash、architecture の UTF-8 byte 長、続いて architecture の byte 列です。architecture に `ThreatWidth=T` をカンマ区切り token として追加し、すでにあれば置き換えます。T には変換後の幅を 10 進数で入れます。省略時は T=L1 です。長さには追加 token を含めます。
- 既存の `Threat=<特徴数>` と `ThreatProfile=<id>` は変更しません。特徴番号の定義も変わりません。`ThreatWidth` は Threat のあるモデルにのみ使え、`0 < T <= L1`、T は 128 の倍数です。
- 既存の FT hash・駒 FT・PSQT の後に、ThreatProfile があればその値（リトルエンディアンの u32）を置き、続いて Threat 重みを置きます。重みは `[特徴 index][T 列]` の行優先、符号付き i8 の raw byte で、padding・bias はありません。その直後は既存の bucket ごとの FC hash・重みです。

## 推論時の加算と量子化

- T 列を i16 accumulator に符号拡張して wrapping 加減算します。i16 の片側駒 FT は L1 列のままで、Threat の前半 T/2 列を駒 FT の `[0,T/2)`、後半を `[L1/2,L1/2+T/2)` に wrapping 加算します。他の列は駒 FT の値を使います。
- 変換後も元のモデルの QA を使います。加算後の値を 0〜QA に収め、前半と後半の対応する列を掛けます。積を QA=127 では右に 7 ビット、QA=255 では右に 9 ビットシフトします。Threat の量子化尺度は駒 FT と同じ整数単位で、追加の scale はありません。後段の量子化・FV_SCALE・PSQT 加算は変更しません。
- PSQT は独立した駒由来 i32 accumulator です。Threat 重みの PSQT 項はありません。
