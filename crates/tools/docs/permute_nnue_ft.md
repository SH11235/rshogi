# permute_nnue_ft — 評価値を保って FT と第 1 全結合層の列を並べ替える

LayerStacks NNUE の Feature Transformer（FT）と各 bucket の第 1 全結合層（L1）を同じ順に並べ替え、新しい標準 `.bin` を作ります。

## クイックスタート

```bash
cargo run --release -p tools --bin permute_nnue_ft -- \
  --nnue "$SHOGI_DATA/nnue/input.bin" \
  --permutation "$SHOGI_DATA/nnue/permutation.json" \
  --output "$SHOGI_DATA/nnue/permuted.bin"
```

入力は SplitSkip 形式の LayerStacks に限ります。DenseConcat 形式のモデルや、Threat または PSQT を含むモデルは使えません。入力や既存のファイルを上書きしないので、出力には新しい名前を指定してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | 必須 | 入力モデル |
| `--permutation PATH` | 必須 | 新しい位置から元の位置を引く JSON 配列 |
| `--output PATH` | 必須 | 並べ替えたモデルの保存先 |

## 順序ファイルの作り方

FT 幅の半分を N として、0 から N − 1 までの整数を重複なく並べます。たとえば FT 幅が 1536 なら、0〜767 の 768 個です。配列の先頭が `[2, 0, 1, ...]` なら、元の列 2 を新しい列 0 に置きます。

FT の前半と後半、各 bucket の L1 入力の両視点に同じ並べ替えを適用します。

## 係数を調整するとき

FT のバイアスと L1 の重みの番号は変換後のファイル順になります。元の `SPSA_NET_ft_b_*` 設定や L1 の重みの番号はそのまま使えません。元モデルに差分を適用してから変換するか、変換後のモデルで調整してください。出力層と L2 の係数の番号は変わりません。
