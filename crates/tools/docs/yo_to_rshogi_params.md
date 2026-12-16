# yo_to_rshogi_params — YaneuraOu の探索パラメータを rshogi に移す

YaneuraOu の `.params` から、対応表に従って必要な値の符号を反転し、rshogi の名前で値を転記します。逆方向は [rshogi_to_yo_params](rshogi_to_yo_params.md) を使います。

## クイックスタート

```bash
mkdir -p spsa_params
cargo run --release -p tools --bin yo_to_rshogi_params -- \
  --yo-params /path/to/suisho10.params \
  --mapping tune/yo_rshogi_mapping.toml \
  --output spsa_params/from_yo.params
```

既存の出力は上書きするので、入力とは別の新しいパスを指定します。変換後に [補正の 3 項を設定する](#補正の-3-項を設定する) の手順を確認してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--yo-params PATH` | 必須 | YaneuraOu の `.params` |
| `--mapping PATH` | `tune/yo_rshogi_mapping.toml` | 名前と符号の対応表 |
| `--base PATH` | — | 転記先のひな形にする rshogi の `.params` |
| `--assume-c-end-r-end` | off | 形式宣言の無いひな形の 6・7 列目を `c_end`・`r_end` として読む。`--base` が必要 |
| `--output PATH` | 必須 | rshogi の `.params` の保存先 |
| `--strict-range` | off | 転記する値が範囲外なら書き込み前にエラーにする |

## 転記先を選ぶ

出力の先頭に `# spsa-format: c-end-r-end-v1` が付きます。YaneuraOu の 6・7 列目は引き継ぎません。対応表に無い項目や、対応する名前が入力に無い項目は、転記先の値が残ります。

- `--base` を省くと [generate_spsa_params](generate_spsa_params.md) と同じ既定値と範囲を使います。`c_end = max(1, round((max-min)/20))`、`r_end = 0.002` です。
- `--base` を指定すると、そのファイルの行を使い、範囲と `c_end`・`r_end` を保ちます。出力と同じ形式宣言が要ります。宣言が無くても 6・7 列目がこの形式だと確認できた場合だけ `--assume-c-end-r-end` を使えます。旧形式の `step,delta` に宣言だけを足したり、このフラグで読み替えたりしないでください。

## 補正の 3 項を設定する

次の 3 項は YaneuraOu に無いため、既定の対応表では自動で変換されません。元の補正式に合わせるには、出力ファイルの `value` を手で設定します。

| 項目 | 設定する値 | 理由 |
|---|---|---|
| `SPSA_CORR_CNT_SS6_WEIGHT`・`SPSA_CORR_HIST_CONT_SS6` | どちらも `0` | 元の式に無い 6 手前（`ss-6`）の項を足さないため |
| `SPSA_CORR_CNT_NO_MOVE` | 転記後の `SPSA_CORR_CNT_WEIGHT` の 8 倍 | 元の値は前の手が無いときもこの重みで補正する前提で調整されているため |

逆方向に変換しても、この 3 項の値は YaneuraOu には移りません。

## 警告とエラー

対応表の `mapping` にも `unmapped.yo` にも無い入力名は警告して無視します。範囲外の値は既定では警告してそのまま転記します。`-2147483648` の符号反転は `i32` で表せないため、`--strict-range` に関係なくエラーになり、出力を更新しません。

新しく調整を始める手順や既存の基準ファイルの移行は [SPSA 実行手順](spsa_runbook.md) を参照してください。
