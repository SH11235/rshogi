# HCPE — 38 バイトの局面レコードの読み方

HCPE（HuffmanCodedPosAndEval）は、局面、評価値、指し手、勝敗を 1 件 38 バイトで記録します。PSV は 1 件 40 バイト、HCPE3 は可変長（1 手に候補手 1 件を付けた 1 局は 46 バイト）です。

## レコードの配置

オフセットは先頭を 0 としたバイト位置です。複数バイトの数値はリトルエンディアンです。

| フィールド | オフセット | バイト数 | 内容 |
|---|---:|---:|---|
| `hcp` | 0 | 32 | Huffman 符号化した局面（HuffmanCodedPos） |
| `eval` | 32 | 2 | 手番に対応する評価値（`i16`、−32768〜32767） |
| `bestMove16` | 34 | 2 | cshogi 形式の指し手。0 は指し手なし |
| `gameResult` | 36 | 1 | 0 は引き分け、1 は先手勝ち、2 は後手勝ち |
| `dummy` | 37 | 1 | 未使用。新規作成では 0、既存レコードの更新では元の値を保持 |

[cshogi の型定義](https://github.com/TadaoYamaoka/cshogi/blob/master/cshogi/_cshogi.pyx) では `bestMove16` の格納型は符号付き 16 ビットです。Rust ではビット列をそのまま扱うため `u16` として読みます。通常手は `to | (from << 7)` で、成りはビット 14 を立てます。駒打ちは `from` に 81〜87 を歩・香・桂・銀・角・飛・金の順で入れます。

## ツールごとに変わる項目

共通の読み書き処理は `gameResult` も元のバイトのまま保持し、局面・指し手・勝敗の意味を検証したり値を正規化したりしません。勝敗の手番に応じた変換、評価値の範囲の制限、不正な勝敗や局面を除く条件は各ツールの説明を参照してください。

| ツール | 扱い |
|---|---|
| [hcpe_to_psv](hcpe_to_psv.md) | HCPE を PSV に変換する。`dummy` は引き継がず `padding` を 0 にする |
| [yardstick_label](yardstick_label.md) | この 38 バイト形式の局面を扱う |
| [rescore_hcpe](rescore_hcpe.md) | `eval` 以外の 36 バイトをそのまま保存する |
| [psv_to_hcpe3](psv_to_hcpe3.md) の `--format hcpe` | `dummy` を 0 にして HCPE を作る |
| [ek_testset](ek_testset.md) の `export-hcpe` | `dummy` を 0 にして HCPE を作る |
