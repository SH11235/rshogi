# spsa_param_diff — SPSA の現在値と基準値の比較

探索パラメータの変更件数と、差の絶対値が大きい順の一覧を表示します。履歴を渡すと、途中で値が動いてから基準値に戻った項目の数も分かります。

## クイックスタート

```bash
cargo run --release -p tools --bin spsa_param_diff -- \
  --current /path/to/run/state.params --base /path/to/base.params \
  --param-values-csv /path/to/run/values.csv
```

エンジンの既定値と現在値だけを比べるときは、`--current` だけを指定します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--current PATH` | 必須 | 現在値の `.params` |
| `--base PATH` | — | 基準の `.params`。省くと rshogi の探索パラメータの既定値を使う |
| `--regex PATTERN` | — | 基準にある名前を正規表現で絞る。該当する項目が無いとエラー |
| `--param-values-csv PATH` | — | 反復ごとの値の履歴。列名がパラメータ名の CSV を指定する |

## 比較する項目

基準に無い名前は表示しません。現在値に無い名前には基準値を使います。`[[NOT USED]]` の行も比較し、同名の行が複数あると最後の値を使います。

`.params` の 3 列目（`value`）は小数を四捨五入して `i32` として読み、非有限値や丸めた後に範囲外になる値は拒否します。履歴 CSV では欠けた値や読み取れない値だけを飛ばすので、履歴が不完全だと変更を見落とすことがあります。

## 出力の読み方

- `final_changed` は現在値が基準値と異なる件数と対象件数、`unchanged` は同じ件数です。行末の割合は変更した項目の割合です。
- 履歴を渡すと、基準値と異なる記録がある件数（`touched`）、無い件数（`never_touched`）、異なる記録があって現在は基準値と同じ件数（`touched_not_final`）も表示します。
- 一覧の `Delta` は `Current − Default` です。差は `i64` で計算するので、`i32` の最小値と最大値の差も表示できます。絶対値が同じなら名前順です。差が 0 の項目は末尾の `unchanged` に名前だけを並べます。
