# hcpe3_to_psv — HCPE3 棋譜から探索した局面を取り出す

dlshogi の可変長棋譜 HCPE3 を開始局面から再生し、探索した局面を 1 件 40 バイトの PackedSfenValue（PSV）に展開します。固定長 38 バイトの HCPE には [hcpe_to_psv](hcpe_to_psv.md) を使います。

## クイックスタート

```bash
cargo run --release -p tools --bin hcpe3_to_psv -- \
  --input "$SHOGI_DATA/teachers/selfplay.hcpe3" \
  --output "$SHOGI_DATA/teachers/selfplay.psv"
```

候補手が 0 件の手も局面の復元に使いますが、その手を指す前の局面は出力しません。全手を出力するとは限らないため、終了時に `Skipped unsearched` を確認してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input FILES` | — | ファイル、ディレクトリ、glob をカンマ区切りで指定する。`--input-dir` とどちらか一方が必須 |
| `--input-dir DIR` | — | 入力を再帰的に探すディレクトリ。`--input` と排他 |
| `--pattern GLOB` | `*.hcpe3` | ディレクトリから探すファイル名のパターン |
| `--output PATH` | 必須 | 出力 PSV。正常終了時に既存ファイルを置き換える |
| `--max-games N` | `0` | 全ファイル通算の対局数の上限。0 は全件 |

## ディレクトリ内の棋譜をまとめる

```bash
cargo run --release -p tools --bin hcpe3_to_psv -- \
  --input-dir "$SHOGI_DATA/teachers/hcpe3" --output out.psv
```

入力ファイルはパスの辞書順に並べ、各ファイルの対局順、指し手順に書き出します。`RAYON_NUM_THREADS` で並列数を変えても出力はバイト単位で一致します。

最大 128 局、合計 16,384 局面を目安にまとめて変換します。最後に加える 1 局は分割しないため、局面数は目安を超えることがあります。メモリ使用量は総ファイルサイズに比例しません。

## 入力形式

1 局の構成は次のとおりです。複数バイトの数値はリトルエンディアンです。

| 項目 | バイト数 | 内容 |
|---|---:|---|
| `hcp` | 32 | 開始局面の HuffmanCodedPos |
| `moveNum` | 2 | 手数（`u16`） |
| `result` | 1 | 下位 2 ビットの 0 は引き分け、1 は先手勝ち、2 は後手勝ち。上位の終局理由は使わない |
| `opponent` | 1 | 使わない |
| 各手（`moveNum` 回） | 1 手あたり 6 + 4 × `candidateNum` | `selectedMove16`（`u16`）、`eval`（`i16`）、`candidateNum`（`u16`）に続いて、候補手ごとに `move16` と `visitNum`（各 `u16`） |

指し手の符号化は [HCPE 形式](hcpe-format.md) と同じです。候補手と訪問数は読み飛ばし、PSV には保存しません。

## 出力の読み方

`Games` は対局数、`Positions` は出力局面数、`Skipped unsearched` は `candidateNum` が 0 だった手の数です。

| PSV の項目 | 内容 |
|---|---|
| `sfen` | 指す前の局面 |
| `score` | その手の `eval`（手番側の値）を変換せずに記録 |
| `move16` | `selectedMove16` を YaneuraOu 形式に変換した値 |
| `game_ply` | 開始手数の情報が無いため 1 から数える。出力しなかった手も含む |
| `game_result` | 手番の勝ちが 1、負けが −1、引き分けが 0 |
| `padding` | 0 |

## 変換が止まったとき

出力には入力と別の通常ファイルを指定してください。同じパスや入力を指すハードリンク、出力先のシンボリックリンクは書き込み前に拒否します。同じディレクトリの `.hcpe3_to_psv_*.tmp` に書き、すべての変換と書き込みが成功したら出力を置き換えます。既存ファイルのモードビットの扱いは [pack_to_psv](pack_to_psv.md#既存のファイルを置き換えるとき) と同じです。

途切れた対局、開始局面の復号失敗、非合法手、勝敗値 3、入出力エラーでは終了コードが非ゼロになり、既存出力を残します。問題のある対局を飛ばす機能はありません。
