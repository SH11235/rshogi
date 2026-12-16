# label_bench_dl — ベンチマーク用の局面に ONNX の静的評価を付ける

`label_bench_positions` や `extract_bench_positions` が出力する JSONL の各局面に、ONNX モデルの価値出力から求めた評価値を追記します。`progress_band`・`eval_band`・`nyugyoku` などの区分ごとに基準値 `eval_deep` と比べて、教師としての精度を調べるときに使います。

## クイックスタート

```bash
export ORT_DYLIB_PATH=/path/to/onnxruntime/lib/libonnxruntime.so
export LD_LIBRARY_PATH=/path/to/onnxruntime/lib:/path/to/cuda/lib64:/path/to/cudnn/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
cargo run --release -p tools --bin label_bench_dl -- \
  --in label_bench.jsonl --out label_bench.dl.jsonl \
  --dlshogi-onnx-model "$SHOGI_DATA/nnue/DL_suisho.onnx" \
  --onnx-gpu-id 0 --onnx-batch-size 1024
```

- `ORT_DYLIB_PATH` が無いと、応答待ちを避けるためエラーで止まります。既定の GPU 推論には GPU 版 ONNX Runtime、CUDA、cuDNN が要ります。[rescore_psv](rescore_psv.md) と同じ設定です。
- 既存の出力ファイルは上書きします。入力の JSON に同名のフィールドがあればその値も置き換えます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--in PATH` | 必須 | 入力 JSONL。各行が文字列の `sfen` を持つ JSON オブジェクト |
| `--out PATH` | 必須 | 出力 JSONL |
| `--out-field NAME` | `eval_dl` | 評価値を書き込むフィールド名 |
| `--dlshogi-onnx-model PATH` | 必須 | 基本 plane・`stm-tokens-v1`・`stm-tokens-v2-*` の ONNX モデル |
| `--onnx-tensorrt` | off | 基本 plane の GPU 推論を CUDA EP（FP32）から TensorRT EP（FP16）に切り替える。CPU・トークン入力では使えない |
| `--onnx-tensorrt-cache DIR` | — | TensorRT 使用時のエンジンキャッシュの保存先 |
| `--onnx-batch-size N` | `1024` | 1 回に推論する最大局面数（1 以上） |
| `--onnx-gpu-id N` | `0` | CUDA デバイス番号。CPU では `--onnx-gpu-id=-1` のように負値を指定する |
| `--onnx-eval-scale X` | `600` | 勝率を cp に直す倍率（正の有限値） |

## モデルと実行環境を選ぶ

標準のビルドは `dlshogi-onnx` を含みます。共有ライブラリを実行時に読むため、ビルド時に libonnxruntime は要りません。`--no-default-features --features nnue-arch` で ONNX を外すと、実行時に再ビルドの案内を出して終了します。`cargo build --release -p tools --bin label_bench_dl` で作り直してください。

`ort` クレート (`api-24`) は ONNX Runtime 1.24 系を想定します。ONNX Runtime のバージョンと CUDA / cuDNN のバージョンは整合させてください（例: ORT 1.24 系は CUDA 12 + cuDNN 9）。TensorRT を使うには TensorRT のライブラリも要ります。初回はエンジンの作成に時間がかかるので、`--onnx-tensorrt-cache` で保存先を指定できます。

このツールは **基本 plane 形式**（features1 = 62ch、features2 = 57ch。DL水匠などの dlshogi 配布モデルと互換）とトークン入力（`stm-tokens-v1`・`stm-tokens-v2-*`） に対応します。拡張 plane 形式（features2 = 86ch）で評価する場合は `rescore_psv` の `--onnx-model`（`aobazero-onnx` feature）を使ってください。モデルの指定方法、メタデータ、CPU・CUDA・TensorRT の対応は [ONNX モデルの入力](onnx-models.md) を参照してください。

## 出力の読み方

有効な行を入力順で書き、指定したフィールド以外はそのまま残します。`eval_dl` は `eval_deep`・`eval_cp_black` と同じ符号の評価値（cp）です。勝率を cp に直し、SFEN が後手番なら符号を反転します。JSON の `stm` は使いません。

空行は読み飛ばします。標準エラー出力の `written` が出力行数です。JSON を読めない行（`parse_errors`）、オブジェクト以外の行（`non_object`）、`sfen` が無いか不正な行（`sfen_errors`）は出力せず、件数を表示します。

## 精度・比較の前提

- FP32 (CUDA EP) と FP16 (TensorRT EP) で評価値は微小に異なります。比較の再現性が要る場合は推論モードを固定してください。
- 詰みに近い局面では予測勝率が 0 や 1 に近づき、換算した cp が上限や下限に張り付きます。`eval_deep` と比べるときは、`eval_band == "mate"` などの条件で該当する行を除いてください。

## メモリ

入力 JSONL は有効な局面を `--onnx-batch-size` 件ずつまとめて読み、推論後に書き出します。ピークメモリはバッチ分の局面・JSON オブジェクトと特徴量のバッファで決まり、入力件数には依存しません。

## 出力先の保護

入力 JSONL と `--dlshogi-onnx-model` に指定したファイルと同じ実体への出力を拒否します。
ONNX モデルから参照される外部 tensor data、ORT のランタイムライブラリ、TensorRT cache 内のファイルは検査対象外です。
同一パス、symlink、hardlink、Windows の大小文字違いを ONNX Runtime のロード前にも検査します。
衝突しない既存出力は上書きされます。同時アクセスや途中失敗時の制約は
[共通の出力保護](tools-reference.md#ラベル評価ツールの出力保護)を参照してください。

## うまくいかないとき

正常時は JSONL を最後まで書いてから直ちに終了します。エラー時にはまれに `corrupted double-linked list` と出て終了コードが 134 になることがあります。標準エラー出力で、その前に出たエラーを確認してください。
