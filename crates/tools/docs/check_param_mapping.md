# check_param_mapping — 探索パラメータの対応表を検査

[build_param_mapping](build_param_mapping.md) などで作った対応表を rshogi の探索パラメータ名と照合します。変換前後の値や、YaneuraOu が公開する USI オプション名も検査できます。

## クイックスタート

```bash
cargo run --release -p tools --bin check_param_mapping -- \
  --mapping tune/yo_rshogi_mapping.toml \
  --yo-params /path/to/yo.params --rshogi-params /path/to/rshogi.params --strict
```

値を検査するには両方の `.params` が要ります。片方だけ指定しても値の検査は行いません。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--mapping PATH` | `tune/yo_rshogi_mapping.toml` | 検査する対応表 |
| `--yo-params PATH` | — | 値を照合する YaneuraOu の `.params` |
| `--rshogi-params PATH` | — | 値を照合する rshogi の `.params` |
| `--strict` | off | 値の不一致や YaneuraOu の公開名と表の差があれば終了コードを 1 にする |
| `--yo-binary PATH` | — | 公開名を調べる YaneuraOu の実行ファイル |
| `--yo-timeout-secs N` | `5` | `--yo-binary` で `usi` の応答を待つ秒数（0 以上の整数） |

## 公開名を照合する

`--yo-binary /path/to/engine` を追加すると、`usi` に応答したオプション名を対応表の `mapping` と `unmapped.yo` にある名前と比べます。時間切れでは警告を出し、取得できた名前だけで検査します。`usiok` もオプション名も得られない場合はエラーです。

## 結果の読み方

| `summary` の項目 | 意味 | 終了コードが 1 になる条件 |
|---|---|---|
| `bad rshogi names` | `mapping` または `unmapped.rshogi` にある、rshogi に存在しない名前 | 1 件以上 |
| `uncovered (info)` | rshogi にあるが表に無い名前 | 件数に関係なく情報のみ |
| `value mismatches` | 符号の変換を考慮しても値が違うか、対応する rshogi の行が無いもの | `--strict` で 1 件以上 |
| `yo only in binary`・`yo only in table` | 実行ファイルだけ、または表だけにある名前 | `--strict` でどちらかが 1 件以上 |

値の照合では YaneuraOu の入力に無い項目を飛ばします。符号反転の結果が `i32` に収まらないときは、`--strict` の有無によらずエラーで終了します。
