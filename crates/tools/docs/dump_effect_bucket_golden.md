# dump_effect_bucket_golden — 利きの bucket ごとに有効な特徴の番号を出力

HalfKaHmMerged に `EffectBucket=` を付けたときの特徴番号を、学習・書き出し側の実装と照合します。

## クイックスタート

```bash
cargo run -p tools --bin dump_effect_bucket_golden > actual.txt
diff -u expected.txt actual.txt
```

引数はありません。`expected.txt` には、同じ固定 5 局面を同じ順・形式で学習側から出力したものを用意します。差分が空なら、bucket 判定と特徴番号の合成結果がビット単位で一致しています。

## 出力の読み方

標準出力には 5 局面 × 2 視点 × 4 設定の 40 行が出ます。`sfen_no` は 0〜4、`B` は先手、`W` は後手で、`idx` は有効な特徴の番号を昇順に並べたものです。

```text
<sfen_no> <B|W> <config_name> : <idx> <idx> ...
```

| config | 説明 |
|--------|------|
| `effect_bucket_2x2_kingfixed` | 2x2 bucket、玉は bucket 0 固定 |
| `effect_bucket_2x2_kingbucketed` | 2x2 bucket、玉も bucket 化 |
| `effect_bucket_3x3_kingfixed` | 3x3 bucket、玉は bucket 0 固定 |
| `effect_bucket_3x3_kingbucketed` | 3x3 bucket、玉も bucket 化 |

## 差分が出たとき

基準データを更新する前に、利きの量子化、玉を bucket に振り分ける設定、圧縮した BonaPiece の領域判定を確認してください。
