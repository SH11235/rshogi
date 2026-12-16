# benchmark — 探索速度の計測

決まった局面を探索させ、処理時間・探索ノード数・NPS を測ります。rshogi の探索を直接呼ぶ内部 API モードと、外部エンジンを USI で動かす USI モードがあり、スレッド数を変えたときの伸び（並列効率）も表示します。

2 つのビルドの探索速度を同じ条件で比べるときは [search_only_ab](search_only_ab.md) を使います。

## クイックスタート

```bash
# 内部 API モード: NNUE ファイルを用意せず、駒得の評価で短く動作を確かめる
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16

# USI モード: 外部エンジンをスレッド数を変えて測る
cargo run --release -p tools --bin benchmark -- \
  --engine /path/to/engine \
  --threads 1,2,4,8
```

- 結果はコンソールに表示し、JSON を `./benchmark_results/` に保存します。
- 内部 API モードでは、`--nnue-file` か `--usi-option MaterialLevel=...` のどちらかで評価関数を指定してください。どちらも無いと評価関数が初期化されず、探索が止まります。
- NNUE の速さを測るときは、`MaterialLevel` を外して `--nnue-file` を指定します。モデルによっては振り分け（routing）の指定も要ります。[NNUE を使うとき](#nnue-を使うとき) を参照してください。

## モード

| モード | 選び方 | 測るもの |
|---|---|---|
| 内部 API | `--internal`、または `--engine` を省く | rshogi の探索を直接呼んだ速さ |
| USI | `--engine PATH` | 外部エンジンを USI で動かした速さ |

`--internal` と `--engine` を両方指定すると、内部 API モードになります。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--engine PATH` | — | USI モードで動かすエンジン |
| `--internal` | off | 内部 API モードにする |
| `--threads LIST` | `1` | 測るスレッド数（カンマ区切り） |
| `--limit-type TYPE` | `movetime` | 探索の制限の種類。`depth`・`nodes`・`movetime` |
| `--limit N` | `15000` | 制限の値（深さ、ノード数、またはミリ秒）。内部 API の `nodes` は全スレッドの合計で打ち切る。USI ではエンジンに `go nodes N` を送る |
| `--tt-mb N` | `1024` | 置換表の大きさ（MB） |
| `--eval-hash-mb N` | `256` | 評価ハッシュの大きさ（MB）。USI では `EvalHash` として送る |
| `--use-eval-hash BOOL` | `true` | 評価ハッシュを使うか（`true` / `false`）。USI では `UseEvalHash` として送る |
| `--nnue-file PATH` | — | 使う NNUE ファイル |
| `--usi-option Name=Value` | — | 追加の USI オプション。1 回に複数の `Name=Value` を並べることも、繰り返して指定することもできる。内部 API では `MaterialLevel` と振り分けの設定だけが効く |
| `--sfens PATH` | 組み込みの 4 局面 | 測る局面のファイル（[局面ファイル](#局面ファイル)） |
| `--iterations N` | `1` | 局面の組を何回繰り返すか |
| `--warmup N` | `0` | 内部 API の `--reuse-search` のとき、本計測の前に全局面を回す回数。通常の集計と JSON には含み、使い回しの分析からは除く |
| `--reuse-search` | off | 内部 API で探索のインスタンスを使い回す（[探索の使い回しの効果を測る](#探索の使い回しの効果を測る)） |
| `--output-dir DIR` | `./benchmark_results` | 結果の JSON の保存先 |
| `-v`、`--verbose` | off | 探索の `info` 行と詳しい結果を表示する |

## 局面ファイル

`--sfens` には、1 行に 1 局面を書いたファイルを渡します。

```text
# コメント行
局面名1 | sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1
局面名2 | sfen ...

# 名前を付けないときは SFEN だけを書く
lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1
```

- 先頭の `sfen ` は、名前のある行でも無い行でも省けます。
- 名前の無い行は `position_<行番号>` という名前になります。

## 結果の読み方

### コンソール

```text
=== Benchmark Summary ===
Engine: YaneuraOu
CPU: AMD Ryzen 9 5950X 16-Core Processor
Cores: 32
OS: Ubuntu

Threads    Total Nodes     Total Time      Avg NPS         Efficiency
----------------------------------------------------------------------
1          30,331,856      19,997ms        1,516,820       100.0%
2          60,569,719      19,999ms        3,028,637       99.8%
4          120,560,234     19,998ms        6,028,614       99.4%
8          241,476,716     19,998ms        12,075,043      99.5%
```

`Efficiency` は並列効率で、スレッド数を 2 つ以上指定したときだけ表示します。`--threads` の先頭の値で測った NPS を基準に、(NPS ÷ 基準の NPS) ÷ スレッド数 × 100 で求めます。先頭を `1` にすると、1 スレッドの NPS をスレッド数倍した理想の値に対する割合になります。

### JSON

結果は毎回 `--output-dir` に保存します。システムの情報、エンジンの情報、すべての計測結果を含みます。

- ファイル名は `YYYYMMDDhhmmss_<エンジン名>_<スレッド数>.json` です。スレッド数は `1-2-4` のようにハイフンでつなぎます。
- エンジン名は、USI モードではエンジンのファイル名、内部 API モードでは `internal` です。Unicode の文字・数字と `-`・`_` は残し、それ以外を `_` に置き換えます。100 バイトを超えるときは UTF-8 の文字の境界で切り詰めます。名前が空のときや取得できないときは `unknown` を使います。

## NNUE を使うとき

NNUE の速さを測るときは、内部 API モードで `--nnue-file` を指定し、`--usi-option MaterialLevel=...` は付けません。標準のビルドでは、`MaterialLevel` を残すと LayerStacks のモデルも含めて駒得の評価が優先されます。

- ヘッダに `ls_bucket=` がある LayerStacks のモデルは、振り分けの `--usi-option` を省きます。
- ヘッダに `ls_bucket=` が無い LayerStacks のモデルでは、振り分けを明示します。たとえば progresskpabs なら次のように指定します。

  ```bash
  --usi-option LS_BUCKET_MODE=progresskpabs \
  --usi-option LS_PROGRESS_BUCKETS=8 \
  --usi-option LS_PROGRESS_COEFF=/path/to/progress.bin
  ```

- 振り分けの方式（`progresskpabsq16` を含む）と進行度係数は [LayerStacks routing 対応表](nnue-routing.md) を、bucket 数と係数の組み合わせや入力の誤りの扱いは [起動時の設定条件](nnue-routing.md#起動時の設定条件) を参照してください。

## USI モードの設定と待ち時間

- USI モードでは `EvalHash` と `UseEvalHash` をエンジンへ送ります。この 2 つを持つエンジンが対象です。
- 専用のオプションの後に、`--usi-option` を指定した順に送ります。同じ名前を指定すると、後の値が使われます。
- 探索の結果を待つ時間は、`movetime` なら指定時間の 2 倍 + 5 秒、`depth` と `nodes` なら 300 秒です。`info` 行が届いても延長しません。
- 待ち時間を過ぎると `stop` を送り、最大 10 秒待ちます。この間に `bestmove` が届いても正常な計測にはせず、タイムアウトで終わります。探索途中の値は計測結果に含めません。

## 探索の使い回しの効果を測る

`--reuse-search` は、内部 API モードで探索のインスタンスを使い回したときの速さの変化を測るモードです。スレッド数ごとに 1 つの `Search` を全局面で使い回し、その中の `SearchWorker` の履歴を引き継ぎます。

- 通常は局面ごとに新しいインスタンスを作ります。
- 分析は `--threads` の先頭のスレッド数だけで行い、局面ごとに最初の本計測（`First run (cold start)`）とそれ以降を比べます。局面ごとに作り直すわけではないので、`First run` にもそれまでの探索の履歴が残っていることがあります。
- 比べるには、各局面の本計測が 2 回以上要ります。局面ごとに 1 回ずつしか測らないとき（`--iterations 1`）は比べる相手が無く、改善率は `+0.0%` と表示されます。`--warmup` を増やしても比べる相手は増えません。
- `--warmup` を足すと、履歴をためてから測れます。ウォームアップの分は使い回しの分析から除きますが、通常の集計と JSON には含みます。

```bash
# 1 回目と 2 回目以降を比べる
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 --reuse-search --iterations 2

# ウォームアップで履歴をためてから測る
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 --reuse-search --warmup 1 --iterations 3 -v
```

```text
=== Reuse Search Analysis ===
First run (cold start): avg NPS = 446,299
Subsequent runs:        avg NPS = 467,615
NPS Improvement:        +4.8%

Position-by-position breakdown:
  Position             | First NPS    | Subseq NPS   | Improvement
  ------------------------------------------------------------
  l4S2l/4g1gs1/5p1p... | 428,151      | 443,129      | +3.5%
  lnsgkgsnl/1r7/p1p... | 533,913      | 570,428      | +6.8%
  ...
```

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| エンジンが止まったまま返らない | `--limit` を小さくする。`--verbose` で `info` 行が出ているかを見る |
| 計測の結果がばらつく | `--iterations` を増やして平均を取る。他のプロセスを止める。CPU の省電力機能を切る |
