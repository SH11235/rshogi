# relabel_hcpe3

HCPE3 を対局ごとに再生し、正の訪問数を持つ手の方策と手番側評価値に ONNX モデルの推論結果を混ぜます。開始局面、実着手、対局の勝敗・終局理由・対局情報、学習行を持たない手は元の値を保ちます。

ビルドには `tools` の既定 feature に含まれる `dlshogi-onnx` を使います。モデルを使う場合は `ORT_DYLIB_PATH` に対応する ONNX Runtime の共有ライブラリを指定してください。[モデル形式と実行環境](../../rshogi-dl/README.md)

```bash
cargo run --release -p tools --bin relabel_hcpe3 -- input.hcpe3 mixed.hcpe3 \
  --model teacher.onnx --alpha-p 0.95 --alpha-v 0.95
```

| 引数 | 既定値 | 用途 |
| --- | --- | --- |
| `input`、`output` | 必須 | 入力と新規出力の HCPE3 パス。処理が成功したときに出力を確定 |
| `--model` | 省略 | 基本 plane または stm-tokens-v1 ONNX。混合率が正なら必須 |
| `--alpha-p`、`--alpha-v` | 各 0 | 方策・評価勝率に占めるモデルの割合（各 0〜1）。両方 0 なら入力をバイト単位でコピー |
| `--temperature` | 1 | 合法手の softmax 温度（正の有限値） |
| `--limit-candidates` | 10 | モデル方策の順位境界（1 以上）。境界で同率の手をすべて残す |
| `--dropoff` | 0.5 | モデルの最大確率から許容する差（非負） |
| `--eval-scale` | 0.0013226 | 評価値を勝率に直す sigmoid の正の係数 |
| `--batch-size` | 32 | 推論する最大局面数 |
| `--gpu-id` | -1 | 負値は CPU、0 以上は CUDA デバイス番号 |

モデル方策は全合法手で正規化します。DeepLearningShogi の再評価は歩の不成など一部の合法手を省きますが、このツールは成りと不成がともに合法なら両方を含めます。正規化後、確率が 1/594 以上、順位境界の確率以上、かつ最大確率との差が指定以内の手を残して再び正規化します。元の訪問分布と混ぜた後、最大剰余法で合計 65,535 票にします。剰余が等しい場合は HCPE3 の着手コードが小さい手を優先します。`--alpha-p 0` なら元の訪問数と順序を保ちます。

絶対値が 30,000 以上の詰み評価は元の値を保ちます。その手の方策は混合できます。それ以外の評価値は勝率と敗率をそれぞれモデルの値と線形に混ぜ、対数オッズから評価値に戻して最寄りの整数に丸め、±29,999 に収めます。これにより、付け替え後も `hcpe3_to_dl_rows --exclude-mate-tail` と `hcpe3_fit_eval_scale` が元の詰み評価を識別できます。学習行への変換では `--value-eval-scale` を本ツールの `--eval-scale` に合わせます。`--value-eval-weight` が 1 なら書き戻した評価値から求めた勝率、0 なら元の対局結果が価値教師になります。[hcpe3_to_dl_rows の使い方](hcpe3_to_dl_rows.md)
