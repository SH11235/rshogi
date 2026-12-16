# rshogi_to_yo_params — rshogi の探索パラメータを YaneuraOu に移す

対応表に従って rshogi の探索パラメータを YaneuraOu の名前に変換し、必要な値の符号を反転します。逆方向は [yo_to_rshogi_params](yo_to_rshogi_params.md) を使います。

## クイックスタート

```bash
cargo run --release -p tools --bin rshogi_to_yo_params -- \
  --rshogi-params /path/to/rshogi.params \
  --mapping tune/yo_rshogi_mapping.toml \
  --base /path/to/yo-base.params --output yo.params
```

YaneuraOu の項目順や範囲を保つには、ひな形を `--base` に渡します。出力には入力と別のパスを指定してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--rshogi-params PATH` | 必須 | rshogi の `.params` |
| `--mapping PATH` | `tune/yo_rshogi_mapping.toml` | 名前と符号の対応表 |
| `--base PATH` | — | ひな形にする YaneuraOu の `.params` |
| `--output PATH` | 必須 | YaneuraOu の `.params` の保存先 |
| `--strict-range` | off | 変換値が範囲外なら書き込み前にエラーにする |
| `--allow-rshogi-defaults` | off | 既定値との一致率の警告を抑える。`--strict-rshogi-defaults` と併用不可 |
| `--strict-rshogi-defaults` | off | 既定値との一致率が 95% 以上ならエラーにする。`--allow-rshogi-defaults` と併用不可 |

## 出力する項目と範囲

- `--base` があると、ひな形にある項目だけを元の順で出し、`min`・`max`・`step`・`alpha` を保ちます。対応が無いか rshogi の入力に値が無い行は、ひな形の値を残します。
  - ひな形では項目名を一意にしてください。同名の行が複数あると、行数と順序は変わりませんが、同名の全行に最後の行の設定を使います。
- 省くと、変換できる項目を対応表の順に出します。変換値を中心に、その絶対値の 2 倍と 8 の大きい方を両側に取り、`i32` の上下限で切り詰めます。`step = max(1, round((max-min)/20))`、`alpha = 0.002` です。

## 警告とエラー

- 入力のうち rshogi の既定値が分かる項目の 95% 以上が既定値と一致すると警告します。調整済みのファイルを選んだか確かめてください。意図的に既定値を使うときは `--allow-rshogi-defaults` を付けます。
- `mapping` に対応が無い rshogi の項目は、`unmapped.rshogi` に記載されたものも含めて一覧に表示し、出力から除きます。転記に必要な rshogi の項目が入力に無いときは警告します。
- 範囲外の値は既定では警告してそのまま書きます。`-2147483648` の符号反転は `i32` で表せないため、`--strict-range` に関係なくエラーになり、出力を更新しません。
