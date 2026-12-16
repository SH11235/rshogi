# hcpe_to_psv — HCPE の教師局面を PSV に変換する

cshogi の [HCPE（HuffmanCodedPosAndEval）](hcpe-format.md) を、YaneuraOu の PackedSfenValue（PSV）に変換します。dlshogi 系の floodgate 検証局面など、公開されている教師・検証データを `nnue-train` の `--data` や `--test-data` に渡すときに使います。

## クイックスタート

```bash
cargo run --release -p tools --bin hcpe_to_psv -- \
  --input "$SHOGI_DATA/validation/floodgate_hcpe_yamaoka/floodgate.hcpe" \
  --output "$SHOGI_DATA/validation/floodgate_hcpe_yamaoka/floodgate.psv"
```

入力は 1 件 38 バイトです。サイズが 38 の倍数でないファイルがあると、変換前に停止します。可変長の棋譜には [hcpe3_to_psv](hcpe3_to_psv.md) を使ってください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input FILES` | — | ファイル、ディレクトリ、glob をカンマ区切りで指定する。`--input-dir` とどちらか一方が必須 |
| `--input-dir DIR` | — | 入力を再帰的に探すディレクトリ。`--input` と排他 |
| `--pattern GLOB` | `*.hcpe` | ディレクトリから探すファイル名のパターン |
| `--output PATH` | 必須 | 出力 PSV（1 件 40 バイト） |
| `--chunk N` | `65536` | まとめて並列変換するレコード数（1 以上） |
| `--threads N` | `0` | Rayon のスレッド数。0 は自動 |

## 複数のファイルをまとめる

```bash
cargo run --release -p tools --bin hcpe_to_psv -- \
  --input-dir "$SHOGI_DATA/teachers/pool" --output out.psv
```

パス順にファイルを並べ、各ファイルの行順を保って連結します。並列に処理しても出力順は一定です。変換中に保持する局面数は `--chunk` で決まり、入力の総件数に依存しません。

## 出力の読み方

| HCPE | PSV | 変換 |
|---|---|---|
| `hcp` | `sfen` | Huffman 符号表が異なるため Apery・cshogi の HuffmanCodedPos を復号し、YaneuraOu の PackedSfen に詰め直す |
| `eval` | `score` | 手番側の cp 値を符号も含めてそのままコピーする。生成元によって異なる詰みの数値も換算しない |
| `bestMove16` | `move16` | cshogi 形式を YaneuraOu 形式（ビット 14 が駒打ち、ビット 15 が成り）に変換する。旧リポジトリ形式とは異なる |
| `gameResult` | `game_result` | 0 は引き分け、1 は先手勝ち、2 は後手勝ち。局面の手番の勝ちを 1、負けを −1、引き分けを 0 にする |
| なし | `game_ply` | 手数情報が無いため 1 固定 |
| `dummy` | `padding` | 入力値を引き継がず 0 にする |

`Converted` は出力件数です。次の行は出力から除き、理由別に数えます。

| 表示 | 理由 |
|---|---|
| `Decode errors` | `hcp` を復号できない |
| `No bestmove` | 終局直前などで指し手が無い（`bestMove16` が 0） |
| `Move errors` | 移動先が範囲外、駒打ちの駒種が不正などで変換できない |
| `Result errors` | `gameResult` が 0・1・2 以外 |

## 一時ファイルと中断

Linux・macOS・Windows で、出力と `<output>.partial` のそれぞれが入力と同じ実体を指していないか、ハードリンクも含めて検査します。既存の `.partial` は上書きするため、最終出力とも別のファイルにしてください。

正常終了時だけ `.partial` を最終名に変更します。Ctrl-C による中断を検知すると一時ファイルの削除を試み、終了コード 0 で終わります。強制終了や書き込みエラーで残ったファイルは、サイズが 40 の倍数でも未完成の可能性があります。
