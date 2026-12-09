# bench_nnue_eval

LayerStacks ネットは最大 64 bucket（PSQT 付きは最大 32）に対応します。`ls_bucket=` は最大 3 軸です。

LayerStacks の bucket mode（`progresskpabsq16` を含む）と progress 係数の保持・再読込みは [routing 対応表](nnue-routing.md) を参照してください。

NNUE の推論処理を ns/op で計測します。探索 NPS や棋力の測定ではありません。

```bash
cargo run -p tools --release --bin bench_nnue_eval -- \
  --nnue-file "$SHOGI_DATA/nnue/model.bin" --iterations 500000 --warmup 10000
```

モデルのアーキテクチャに対応する feature を有効にしてビルドしてください。

## full モード（既定）

内蔵の5局面を使い、次を別々に計測します。

- `refresh_ns`: 全局面を巡回する accumulator の refresh。
- `eval_ns`: **局面0（初期局面）固定**で準備済み accumulator から評価。計測前に独立した fresh evaluator と値を照合し、固定局面で warmup します。計測ループに refresh・モデル複製・割り当ては含みません。
- `total_ns`: 全局面を巡回し、各回で refresh + evaluate。上の2項の単純な和ではありません。
- `evals_per_sec`: refresh + evaluate の throughput（`1e9 / total_ns`）。

人向け表示の後に JSON を出します。既存の数値キーに加え、`eval_scope: "fixed-position"`、`eval_position_index: 0`、`eval_sfen` が eval-only の対象を記録します。
以前の eval-only は局面0の accumulator のまま異なる局面を渡していたため、この固定局面の測定値と同条件の指標として比較できません。過去の refresh + eval や探索 NPS まで一括で再解釈しないでください。

## モードとオプション

| オプション | 意味 |
|---|---|
| `--nnue-file` | 必須。モデルファイル |
| `--mode` | `full`（既定）、`layer-stack-propagate`、`layer-stack-eval`、`layer-stack-refresh-cache`、`layer-stack-update-cache` |
| `--iterations` | 反復数。既定500000。full では正数必須 |
| `--warmup` | 計測前の反復数。既定10000 |
| `--ls-bucket-mode` | spec のない LayerStacks ネットでは必須 |
| `--ls-progress-coeff` | 進行度係数。指定時は bucket 計算のマイクロベンチも実行 |
| `--ls-progress-buckets` | 進行度方式を使う場合の推論 bucket 数。この方式では必須 |

ネットのヘッダに `ls_bucket=` がある場合、全モードで同じ spec を使います。
上の 3 つの routing オプションを指定すると競合エラーになります。
LayerStacks 専用モードでは、事前選択した bucket の分布と `bucket_mode: "spec"` を出力します。

LayerStacks 専用モードは各局面に対応する入力・accumulator を事前準備する既存経路です。`layer-stack-propagate` は dense 部、`layer-stack-eval` は準備済み accumulator の評価、`layer-stack-refresh-cache` はキャッシュ付き refresh、`layer-stack-update-cache` は1手差分の更新を計測します。bucket 分布も出力します。full の固定局面 eval-only とは測定範囲が異なります。
`layer-stack-propagate` が使う L1 入力には、ネットの QA（127 または 255）と Threat 設定が反映されます。

これらのモードは静的 LayerStacks 専用の reader でモデルを読み直します。同じビルドの
他 crate 経由で universal edition の `nnue-runtime-dimensions` が feature 統合されていても、
静的構造のまま計測できます。
`Architecture:` 行と JSON の `arch` は静的 net の spec 名（例 `LayerStacks-1536-16-32-CReLU`）で、
build 構成によって変わりません。

比較時は実行バイナリの commit、build feature、CPU、モデル、routing 設定、モードと反復数を保存してください。

### L2=64 の専用モデル

静的 LayerStacks の解析には、モデルの寸法に合わせて
`--features layerstacks-1024x15x64`、`--features layerstacks-1536x15x64`、
`--features layerstacks-2304x15x64` または `--features layerstacks-3072x15x64`
をビルド時に追加する。L2 の中間出力も指定した幅で計算する。

起動時の bucket 数・係数の組合せと入力エラー時の扱いは、[native routing の設定条件](nnue-routing.md#起動時の設定条件)を参照してください。
