# generate_spsa_params — 探索パラメータの既定値から SPSA の初期ファイルを生成

rshogi の探索パラメータ一覧（`SearchTuneParams::option_specs()`）から、[spsa](spsa.md) で調整を始めるための基準ファイル（canonical）を作ります。LayerStacks の係数を調整する場合は [generate_net_spsa_params](generate_net_spsa_params.md) を使います。

## クイックスタート

```bash
mkdir -p spsa_params
cargo run --release -p tools --bin generate_spsa_params -- \
  --output spsa_params/defaults.params
```

既存のファイルは上書きします。調整済みの値は取り込まないので、比較や移行のときは必ず別の名前で保存してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--output PATH` | 必須 | 生成する `.params` の保存先 |

## 出力の読み方

先頭の `# spsa-format: c-end-r-end-v1` に続き、1 行に 1 項目ずつ `name,int,value,min,max,c_end,r_end` の順で書きます。

- `value`・`min`・`max` はエンジンの既定値と範囲です。
- 終端の摂動幅は `c_end = max(1, round((max-min)/20))`、学習率は `r_end = 0.002` です。

## 調整済みの値を引き継ぐ

元のファイルと生成したファイルで名前を照合し、対応する `value` 列だけを生成したファイルに転記します。値が範囲内に収まるか、学習率が適切かを確認してから使ってください。詳しくは [パラメータファイルの形式と移行](spsa_runbook.md#7-params-ファイルの形式と移行) を参照してください。
