# build_param_mapping — YaneuraOu と rshogi の探索パラメータの対応表を作る

同じ調整結果を表す 2 つの `.params` から、値が同じか符号だけが逆の項目を探して対応の候補を作ります。確認済みの表を照合するには [check_param_mapping](check_param_mapping.md) を使います。

## クイックスタート

```bash
cargo run --release -p tools --bin build_param_mapping -- \
  --yo-params /path/to/yo.params --rshogi-params /path/to/rshogi.params \
  --output mapping.toml
```

値が偶然一致することもあります。既存の表を上書きせず、出力を確認してから使ってください。どちらの入力も同名の項目が重複するとエラーです。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--yo-params PATH` | 必須 | YaneuraOu の `.params` |
| `--rshogi-params PATH` | 必須 | rshogi の `.params` |
| `--output PATH` | 必須 | 対応表の候補を保存する TOML |

## 出力の読み方

rshogi の既定値と異なる項目と、既定値の分からない項目を名前順に調べます。0 と `i32` の最小値（`-2147483648`）は同じ値だけを探します。最小値は符号を反転すると `i32` に収まりません。

| 出力先 | 内容 |
|---|---|
| `mapping` | 候補が 1 件で、まだ別の項目に割り当てていない組。符号が逆なら `sign_flip = true` |
| `ambiguous` | 候補が複数あるか、唯一の候補をすでに別の項目に割り当てたもの |
| `unmapped.rshogi` | 調べた項目のうち候補が無いもの |
| `unmapped.yo` | `mapping` に採用しなかった YaneuraOu の項目 |

`ambiguous` の候補は TOML のコメントとして出力します。手で選んだ組を `mapping` に加えるときは、rshogi と YaneuraOu のどちらの名前も既存の対応と重複しないことを確認してください。`unmapped` に残っている名前はそこからも外してください。
