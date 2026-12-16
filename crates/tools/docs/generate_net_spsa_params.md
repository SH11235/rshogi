# generate_net_spsa_params — LayerStacks の係数を調整する初期ファイルの生成

学習済みの LayerStacks NNUE から、[spsa](spsa.md) で係数ごとの整数の差分（delta）を調整するための `.params` を作ります。探索パラメータを調整するときは [generate_spsa_params](generate_spsa_params.md) を使います。

## クイックスタート

```bash
mkdir -p spsa_params
cargo run --release -p tools --bin generate_net_spsa_params -- \
  --nnue "$SHOGI_DATA/nnue/model.bin" \
  --output spsa_params/net.params
```

- 既定では出力層の重みとバイアスを調整します。エンジンは元の係数に差分を足すので、どの行も `value` は 0 から始まります。
- 調整後に元のモデルを照合できるよう、先頭行に SHA-256 がある生成ファイルを保管してください。既存の出力は上書きします。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | 必須 | 入力の LayerStacks NNUE（`.bin`）。ファイル名は UTF-8 |
| `--output PATH` | 必須 | 生成する `.params`。入力と同じ実体を指すパス（ハードリンクを含む）や出力先のシンボリックリンクは書き込み前に拒否する |
| `--targets LIST` | `out_w,out_b` | 対象の種類をカンマ区切りで指定する。空の項目は不可 |
| `--select RULE` | `all` | 全係数（`all`）、元の値が 0（`zero`）、元の値の絶対値が T 未満（`abs-below=T`）。T は 0 以上の整数（`i64`） |
| `--range KIND=N` | 種類別 | 差分の範囲を ±N にする。正の整数（`i32`）。種類ごとに 1 回指定できる |
| `--c-end KIND=C` | 種類別 | 終端の摂動幅を C にする。正の整数（`i32`）。種類ごとに 1 回指定できる |
| `--max-params N` | `4096` | 出力するパラメータ数の上限（1 以上）。超えるとエラー |

## kind と既定値

| 種類 | 対象 | 格納型 | 差分の範囲 | `c_end` |
|---|---|---|---:|---:|
| `out_w` | bucket ごとの出力層の重み | `i8` | ±24 | 2 |
| `out_b` | bucket ごとの出力層のバイアス（`index=0`） | `i32` | ±512 | 32 |
| `ft_b` | 全 bucket 共通の Feature Transformer のバイアス | `i16` | ±48 | 4 |
| `l2_w` | bucket ごとの第 2 全結合層の重み | `i8` | ±24 | 2 |

既定値は暫定値です。Stockfish のネットワークの SPSA で最終的な変化が整数で ±6 程度だったことを目安に、終端の摂動幅をその 1/3〜1/2、探索範囲を数倍にしています。`out_b` は `FV_SCALE` で割る前の `i32` なので、終端の摂動幅は `i8` の重みの 16 倍です。本番の前に [摂動幅と学習率を決める](spsa_runbook.md#摂動幅と学習率を決める) に従い、±c の短い対局で幅を調整してください。

## 対象の絞り込みと上書き

次の例では 4 種類から元の値が −7〜7 の係数を選び、重みとバイアスの一部に種類別の設定を使います。

```bash
cargo run --release -p tools --bin generate_net_spsa_params -- \
  --nnue "$SHOGI_DATA/nnue/model.bin" --output spsa_params/selected.params \
  --targets out_w,out_b,ft_b,l2_w --select 'abs-below=8' \
  --range out_w=16 --range ft_b=32 --c-end out_w=1 --max-params 12000
```

未知の種類を指定するとエラーになります。`--targets` 内で同じ種類を複数回指定しても 1 件にまとめます。`--range` と `--c-end` は、それぞれ同じ種類を 2 回以上指定するとエラーになります。`--select abs-below=0` では 1 件も選ばれません。

## 出力の読み方

- 先頭の `#` 行にモデルのファイル名、SHA-256、アーキテクチャ、bucket 数を記録します。次の `# spsa-format: c-end-r-end-v1` は 6・7 列目が `c_end`・`r_end` であることを示します。`r_end` は一律 `0.002` です。
- 各行の末尾の `// base=<値>` が元の係数です。出力順は表の上から順に、各種類の中では bucket、`.bin` 内の通し番号の昇順です。全結合層の重みの SIMD 用の埋め草の列は除きます。

## SPSA に渡す

事前に `RSHOGI_EMBED_SPSA_PARAMS` を設定せずに `rshogi-usi` をビルドしてください。SPSA の値を焼き込んだエンジンは `SPSA_NET_*` を USI オプションとして公開しません。

`spsa` は `target/release/rshogi-usi`、`target/debug/rshogi-usi` の順で探します。別の場所にある実行ファイルは `--engine-path` で指定してください。Windows では自動探索時に `.exe` が付かないため、リリースビルドを使う場合は次の例に `--engine-path target/release/rshogi-usi.exe` を追加してください。

初期値とエンジンのオプション定義に同じファイルを指定します。形式の追加指定は要りません。

```bash
cargo run --release -p tools --bin spsa -- \
  --run-dir runs/spsa/net-example --init-from spsa_params/net.params \
  --total-pairs 6400 --engine-args=--spsa-net-spec \
  --engine-args=spsa_params/net.params \
  --usi-option EvalFile="$SHOGI_DATA/nnue/model.bin"
```

調整した差分をモデルに書き込むには [apply_net_spsa_params](apply_net_spsa_params.md) を使います。

## 対応するモデルとメモリ

エンジンのビルド時の構成に縛られず、bucket 数、層の次元、Feature Transformer の種類、PSQT・Threat の有無が異なる LayerStacks を扱えます。LayerStacks 以外のモデルや末尾に余分なバイトがあるファイルは拒否します。

入力と SHA-256 は順に読みながら処理し、構造を調べるときは圧縮された Feature Transformer の重みを読み飛ばします。メモリには展開したバイアス、全 bucket の全結合層のデータと、生成するテキストを保持します。
