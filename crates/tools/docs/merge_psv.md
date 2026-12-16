# merge_psv

PSV をレコードの順序を保って結合します。

```bash
cargo run -p tools --release --bin merge_psv -- \
  --input-dir "$SHOGI_DATA/teachers/shards" --pattern 'train_*.bin' \
  --output "$SHOGI_DATA/teachers/merged.psv"
```

[使い方とオプション](pack_tools.md#merge_psv)を参照してください。
出力が入力と同じ実体（hardlink を含む）を指す場合や、出力自体が symlink の場合は拒否します。

## ほかのプログラムから呼ぶ

GUI やスクリプトから呼ぶための `--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` は
[ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。

進みは局面数です。停止要求は `--write-chunk-records` の区切りで見て、そこまでに結合した出力を途中までの
ファイルとして残します（`artifacts` に `complete: false`）。`--validate-only` は出力先の親ディレクトリを作りません。
