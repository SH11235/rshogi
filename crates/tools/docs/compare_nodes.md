# compare_nodes — 2 つのエンジンの探索結果を比べる

2 つの USI エンジンを同じ局面・同じ探索条件で動かし、深さごとの探索ノード数と最善手を比べ、局面ごとの処理時間を記録します。YaneuraOu と探索をそろえる調査や、同じエンジンで設定や実装の変更による違いを調べるときに使います。`--strict` を付けると、取得した探索情報が一致し、指定の深さまで読み切ったかを検証できます。

## クイックスタート

設定ファイルの見本をコピーし、エンジンと評価関数のパスを書き換えてから実行します。

```bash
cp compare_nodes.toml.example compare_nodes.toml
cargo run --release -p tools --bin compare_nodes -- \
  --sfens /path/to/positions.txt \
  --depth 20 \
  --nodes-a 100000000 \
  --nodes-b 100000000 \
  --workers 8
```

1 局面だけを調べるときは、`--sfens` の代わりに `--sfen` を使います。

```bash
cargo run --release -p tools --bin compare_nodes -- \
  --sfen startpos \
  --depth 20 \
  --workers 1
```

- エンジン（`--engine-a`・`--engine-b`）は、コマンドラインか設定ファイルのどちらかで必ず指定します。
- 局面（`--sfens` か `--sfen`）は設定ファイルには書けないので、コマンドラインで指定します。
- 結果はデフォルトでは `results/YYYYMMDD-HHMMSS/` に保存します（[出力ファイル](#出力ファイル)）。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--config FILE` | `compare_nodes.toml` | 設定ファイル（TOML）。ファイルが無ければ設定なしとして扱う。あるのに読めない、または解釈できないときはエラーで終わる |
| `--engine-a FILE` | 設定ファイルの値 | エンジン A の実行ファイル |
| `--engine-b FILE` | 設定ファイルの値 | エンジン B の実行ファイル |
| `--options-a LIST` | 設定ファイルの値、なければ空 | エンジン A だけに送る USI オプション。`NAME=VALUE` をカンマ区切り |
| `--options-b LIST` | 設定ファイルの値、なければ空 | エンジン B だけに送る USI オプション。`NAME=VALUE` をカンマ区切り |
| `--hash MB` | `64` | 両エンジンの置換表の大きさ |
| `--eval-a PATH` | 設定ファイルの値、なければ送らない | エンジン A に `EvalFile` として送るパス |
| `--eval-b PATH` | 設定ファイルの値、なければ送らない | エンジン B に `EvalDir` として送るパス |
| `--sfens FILE` | — | 1 行 1 局面の SFEN のファイル。`--sfen` とは同時に使えない |
| `--sfen SFEN` | — | 1 つの局面。`startpos` か SFEN の文字列。`--sfens` とは同時に使えない |
| `--depth N` | `10` | 探索する深さ |
| `--nodes-a N` | — | エンジン A のノード数の上限（1 以上）。指定すると `go depth N nodes M` を送り、指定の深さに達する前に打ち切られた局面を `a_truncated` として記録する |
| `--nodes-b N` | — | エンジン B のノード数の上限（1 以上）。`--nodes-a` と同じく、打ち切られた局面を `b_truncated` として記録する |
| `--sample N` | `0` | 入力から選ぶ局面の数。0 はすべて。`--seed` で決まる同じ局面を選ぶ |
| `--seed N` | `42` | 局面を選ぶ乱数の種 |
| `--workers N` | 使えるコア数の半分 | 並列に動かすワーカーの数。最小は 1 |
| `--output-base DIR` | `results` | 結果のディレクトリを作る親のディレクトリ |
| `--reuse-engine` | off | エンジンを局面の間で使い回し、置換表をためながら 1 局面ずつ処理する |
| `--strict` | off | 全局面の nodes・score・PV・bestmove と、指定の深さまで読み切ったかを検証し、不一致・未完了・欠損があれば非ゼロで終わる。コマンドラインだけで指定できる（[strict モード](#strict-モードで探索結果を検証する)） |

コマンドラインと設定ファイルの両方にある項目は、コマンドラインの値を使います。

## 設定ファイル

見本は `compare_nodes.toml.example` にあります。

```toml
engine_a = "./target/release/rshogi-usi"
engine_b = "/path/to/YaneuraOu/source/YaneuraOu-by-gcc"

options_a = ["Threads=1"]
options_b = ["FV_SCALE=24", "Threads=1", "PvInterval=0"]

hash = 512
eval_a = "/path/to/eval/model.bin"
eval_b = "/path/to/eval/model-dir"
depth = 25
nodes_a = 100000000
nodes_b = 100000000
seed = 42
output_base = "results"
```

書ける項目は `engine_a`、`engine_b`、`options_a`、`options_b`、`hash`、`eval_a`、`eval_b`、`depth`、`nodes_a`、`nodes_b`、`seed`、`output_base` です。

## 出力ファイル

結果は `<output_base>/YYYYMMDD-HHMMSS/` に保存します。

| ファイル | 内容 |
|---|---|
| `meta.json` | エンジン、評価関数、深さ、ノード数の上限、ワーカー数、入力の条件などの実行の記録 |
| `results.jsonl` | 局面ごとの、深さ別のノード数・評価値・PV・最善手・差・処理時間と、`a_truncated`・`b_truncated` |
| `summary.txt` | 冒頭の設定、読み切れなかった局面の数、深さ別の集計、最善手の一致率、差の分布、差の大きい局面 |
| `divergent_sfens.txt` | 取得した深さの集合、または同じ深さのノード数に差がある局面の SFEN。そうした局面があるときだけ作る |

### 打ち切られた局面

ノード数の上限で指定の深さを読み切れなかった局面は `truncated` として記録し、全 depth の完全一致の集計から除きます。

打ち切られた深さの `info` をエンジンが出さない場合、`results.jsonl` に残るのは最後に完了した深さまでの `nodes` だけです。この値は実際に使ったノード数（上限以下）を表さず、それより少なく出ることがあります。

### エラーで終わるとき

- エンジンが `usiok`・`readyok`・`bestmove` を返す前に標準出力を閉じると、その局面はエラーになります。
- 1 局面でも比較に失敗すると、成功した分の結果とサマリを保存してから非ゼロで終わります。このときの結果は一部の局面だけのものです。
- 応答を返さずに動き続けるエンジンには、待ち時間の上限を設けていません。
- JSONL・サマリ・差のある局面のファイルの書き込みや flush に失敗したときも非ゼロで終わります。途中まで書かれたファイルが残るため、エラーで終わったときの出力を完全な比較結果として扱わないでください。

## strict モードで探索結果を検証する

リファクタリングの前後などで、取得した探索情報が一致するかを確かめるには、`--strict` を付けます。探索時間や NPS は比べません。

```bash
cargo run --release -p tools --bin compare_nodes -- \
  --engine-a /path/to/before-engine \
  --engine-b /path/to/after-engine \
  --sfens /path/to/positions.txt --depth 12 --workers 1 --strict
```

すべての局面が次の条件を満たせば終了コードは 0、1 つでも満たさなければ 1 です。

| 条件 | 満たさないときの判定 |
|---|---|
| 両エンジンの結果がそろっている。起動や探索の失敗で結果が残らなかった局面は満たさない | 欠損 |
| ノード数の上限の有無によらず、両方の最大の depth が指定の深さ以上。depth の情報が無いときも満たさない | 未完了 |
| 取得した depth の集合が同じで、各 depth の nodes、score（cp / mate の種類と値）、PV が一致する。片方にしか無い depth は欠損、片方の score が無いときは不一致 | nodes・score・PV の不一致、または欠損 |
| 各エンジンの最後の depth の PV 同士が一致し、bestmove 同士も一致する | PV・bestmove の不一致 |

- 判定の理由は、局面の番号と SFEN とともに、標準エラー出力・標準出力・`summary.txt` の末尾に出します。`nodes`・`score`・`PV`・`bestmove`・未完了・欠損を区別して表示します。
- 比べた値は、`results.jsonl` の `a_depths`・`b_depths`（`score_cp`、`score_mate`、`pv` を含む）と `a_bestmove`・`b_bestmove` に残ります。
- 失敗した局面の行は `results.jsonl` に残りませんが、strict のサマリには欠損として載ります。
- 比べるのは受け取った `info` です。各 depth では最後の `multipv=1` にあたる行を使います。両方とも受け取っていない途中の depth や score・PV は検証できません。
- `a_truncated`・`b_truncated`、ノード数の集計、`divergent_sfens.txt` の意味は通常のモードと同じです。strict モードの未完了や、score・PV・bestmove だけの差は strict のサマリで確認してください。

`--strict` を付けないときは、差や読み切れなかった局面があってもエラーでは終わりません。ただし、通信・設定・ファイルの入出力のエラーや、局面の結果の欠損があれば、通常のモードでも非ゼロで終わります。
