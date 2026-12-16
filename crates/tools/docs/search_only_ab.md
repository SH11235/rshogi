# search_only_ab — 探索区間の A/B 計測

2 つの USI エンジン（baseline と candidate）を同じ局面で、思考時間か訪問数を固定して交互に動かし、探索中の区間だけの cycles/node と instructions/node を比べます。起動、評価関数の読み込み、`isready` までの時間は計測に含めません。NPS に加えて CPU のハードウェアカウンタでも比べるので、数 % 未満の差を局面ごとに見分けられます。

エンジン 1 つの速さやスレッド数による伸びを測るときは [benchmark](benchmark.md) を使います。

## クイックスタート

```bash
cargo build --release -p tools --bin search_only_ab
./target/release/search_only_ab \
  --baseline engines/before.exe --candidate engines/after.exe \
  --positions positions.txt \
  --movetime-ms 10000 --pattern abba --alternate-rounds --rounds 8 \
  --threads 1 --hash-mb 256 --cpu 2 \
  --eval-file /path/to/net.bin --usi-option FV_SCALE=14 \
  --json-out result.json
```

- 先に同じバイナリ同士（A/A）で 1 回測り、計測が安定していることを確かめてから A/B の結果を見ます。手順は [結果の読み方](#結果の読み方) を参照してください。
- Linux は `perf`、Windows は ETW でカウンタを読みます。Windows では管理者権限が要ります（[計測の方式](#計測の方式)）。
- `--baseline` と `--candidate` には、PATH から探すコマンド名ではなく、開けるファイルのパスを渡します。計測の前に両方のファイルの SHA-256 を記録するためです（[計測したバイナリの記録](#計測したバイナリの記録)）。

## 局面ファイル

`--positions` には 1 行に 1 局面を書きます。各行は次のどれかです。

- `position ...`
- `startpos` または `startpos moves ...`
- `sfen ...` または SFEN そのまま
- `名前 | ` に続けて上のどれか（例: `hirate-like | lnsgkgsnl/1r7/... b - 9`）

`#` で始まる行と空行は読み飛ばします。4 局面の見本が `crates/tools/docs/fixtures/search_only_sentinel_4pos.txt` にあります。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--baseline PATH` | 必須 | 基準のエンジンの実行ファイル |
| `--candidate PATH` | 必須 | 比べるエンジンの実行ファイル |
| `--positions PATH` | 必須 | 局面ファイル |
| `--movetime-ms N` | `10000` | 1 回の探索の思考時間（ミリ秒） |
| `--nodes N` | — | `go nodes N` で訪問数を固定して探索する（1 以上）。`--movetime-ms` とは同時に使えない |
| `--nodes-timeout-ms N` | `300000` | `--nodes` のとき `bestmove` を待つ上限（ミリ秒、1 以上）。`--nodes` が必要 |
| `--dl-stats` | off | rshogi-dl-usi の推論の統計を記録する（[DL エンジンを訪問数で比べる](#dl-エンジンを訪問数で比べる)） |
| `--pattern STR` | `abba` | 1 ラウンドで baseline（a）と candidate（b）を走らせる順。例: `abba`、`baab`、`ab` |
| `--alternate-rounds` | off | 偶数番目のラウンドで a と b を入れ替える（[順序の入れ替え](#順序の入れ替え)） |
| `--rounds N` | `1` | ラウンドの数（`--pattern` を繰り返す回数）。`--alternate-rounds` では偶数がよい |
| `--threads N` | `1` | エンジンに送る `Threads` |
| `--hash-mb N` | `256` | エンジンに送る `USI_Hash` と `Hash`（MB） |
| `--eval-file PATH` | — | エンジンに送る `EvalFile` |
| `--material-level STR` | `none` | エンジンに送る `MaterialLevel` |
| `--usi-option Name=Value` | — | 両方のエンジンに送る USI オプション |
| `--baseline-usi-option Name=Value` | — | baseline だけに送る USI オプション |
| `--candidate-usi-option Name=Value` | — | candidate だけに送る USI オプション |
| `--cpu N` | — | 論理 CPU N に固定して走らせる（両 OS）。`--cpus` とは同時に使えない。Windows では 1 つの processor group の中の CPU（64 ビット版は 0〜63）を指定し、エンジンの優先度も「高」にする |
| `--cpus LIST` | — | 局面を分けて、カンマ区切りの各 CPU に固定して並列に測る。Linux だけ（Windows ではエラー）。`--cpu` と `--cpus` を両方省くと CPU を固定しない |
| `--perf-events LIST` | `cycles,instructions,branches,branch-misses,cache-references,cache-misses,L1-dcache-load-misses` | Linux で `perf stat` に渡すイベント。`cycles` と `instructions` の計測値が必須 |
| `--pmc-sources LIST` | `TotalCycles,InstructionRetired` | Windows で読むカウンタ（最大 8 個）。`wpr -pmcsources` で出る名前を指定する（大文字小文字は区別しない）。`TotalCycles` と、`InstructionRetired` か `InstructionsRetired` が必須 |
| `--json-out PATH` | — | 結果の JSON を保存する（[JSON の中身](#json-の中身)） |
| `-v`、`--verbose` | off | 詳しいログを表示する |

`--usi-option`・`--baseline-usi-option`・`--candidate-usi-option` は繰り返して指定できます。

エンジンから USI オプションの一覧を受け取れたときは、`Threads`・`USI_Hash`・`Hash`・`MaterialLevel`・`EvalFile` と `Name=Value` の追加オプションを、一覧にあるものだけ送ります。一覧が空のときは確かめずに送ります。

## エラーで止まる条件

- `--nodes` か `--dl-stats` を指定したときは、エンジンの `info string Error:` を次のように扱います。
  - `setoption` を送ってから `readyok` までに受け取ると、計測を始めずに終わります。
  - `position` を送ってから `bestmove` までに受け取ると、その探索の失敗として報告します。
- Windows では、カウンタの値を信頼できない探索を検出するとエラーで終わります（[Windows で計測をやめる条件](#windows-で計測をやめる条件)）。

## 結果の読み方

- `summary.cycles_per_node_delta_pct` は、全局面をまとめた cycles/node の差（%）です。
- 局面ごとの差は、`samples[]` を `position_index` と `variant` ごとに nodes・cycles・instructions を合計してから割り算して求めます。
- A/B の結果を見る前に、同じバイナリ同士（A/A）を 1 回測ります。cycles/node の差が ±0.1 % 程度、局面ごとの個々の探索の結果のばらつきが 1 % 以内なら、計測は安定しています。幅が数 % に広がるときは、背景の負荷（Defender のリアルタイム保護、検索のインデクサ、他のビルドなど）を疑ってください。
- A/A で分かるのは計測の再現性で、ビルドごとのコードの配置の差は含みません。baseline と candidate が別のビルドなら、何度測っても配置の差は同じ向きに出ます。instructions/node が変わらず cycles/node だけが 1 % 前後動くときは、同じバイナリで USI オプションを使って経路を切り替えて測るか、配置を変えた複数のビルドで差の向きがそろうかを確かめてください。

### 計測の環境

- CPU を固定し、開始時と計測中の cargo・rustc や背景の負荷を外部で記録します。並行してビルドが走っていた結果は採りません。
- Linux で複数スレッドを複数のコアに固定するときは、`taskset -c 2-5 search_only_ab ... --threads 4` のように親プロセスから affinity を引き継がせます。この場合、1 つの CPU に固定する `--cpu` と、局面を並列にする `--cpus` は指定しません。

## JSON の中身

`--json-out` の JSON は次のブロックを持ちます。基本の形は両 OS で同じです。計測するイベントは Linux では `cli.perf_events`、Windows では `cli.pmc_sources` に記録し、Windows では `samples[].perf.extra` に追加のカウンタも記録します。

| ブロック | 内容 |
|---|---|
| `system_info` | 計測した環境 |
| `cli` | 実行した条件。`cli.alternate_rounds` に順序の入れ替えの有無を記録する |
| `positions` | 読み込んだ局面の一覧 |
| `samples` | 1 回の探索ごとの値 |
| `blocks` | 局面とラウンドの組ごとの順と比（下の表） |
| `summary` | baseline と candidate ごとの合計と差（%） |
| `binaries` | 両エンジンの SHA-256 とサイズ |

### blocks

`blocks[]` は実測の `samples` から作り、ラウンド → 局面の番号の順に並べます。1 つの block は 1 局面 × 1 ラウンドです。threads や MultiPV などの条件は `cli` を見てください。

| フィールド | 意味 |
|---|---|
| `round`・`position_index`・`position_name` | ラウンドと局面。番号はコメントと空行を除いた入力順で 1 から数える。同じ名前の局面も別の block にする。番号は `positions` と `samples` にも記録する |
| `order` | 実行した順（`sequence_index` の順）。例: `abba`、`baab` |
| `baseline_runs`・`candidate_runs` | block の中の各側の実行回数 |
| `nodes_ratio` | 1 回の探索あたりの平均 nodes の candidate / baseline の比 |
| `nps_ratio` | 合計 nodes ÷ 合計 info time の candidate / baseline の比（NPS を整数に丸めない） |
| `cycles_per_node_ratio`・`instructions_per_node_ratio` | 合計のカウンタ ÷ 合計 nodes の candidate / baseline の比 |

- 比が 1 なら差はありません。`100 * (ratio - 1)` が差（%）です。
- 分母が 0、片方の sample が無い、必要なカウンタが欠けたなど、比を決められないときは `null` です。
- `summary` は全体をまとめた集計で、信頼区間ではありません。
- block の比から信頼区間を自分で求めるときは、同じラウンドの局面を独立な繰り返しとして数を水増ししないでください。たとえば、局面ごとの log 比をラウンドの中で平均し、そのラウンドの平均を標本にします。

## 計測したバイナリの記録

パスだけでは、後から「どのビルドの結果か」を示せません。そこで計測を始める前に、baseline と candidate の実行ファイルを 1 回ずつ、一定の大きさに分けて順に読み、SHA-256 とバイト数を記録します。読めないときは計測に入らずにエラーで終わります。

標準出力の先頭に次の行を出すので、ログだけでもバイナリを特定できます。

```text
[binary] baseline: sha256=<64 桁の 16 進> size_bytes=<バイト数> path=<--baseline の値>
[binary] candidate: sha256=<64 桁の 16 進> size_bytes=<バイト数> path=<--candidate の値>
```

2 つの SHA-256 が同じとき（A/A や、USI オプションで経路を切り替える同じバイナリの計測）は、`[binary] info: ...` を 1 行足すだけで、エラーにはしません。

JSON には `binaries` として保存します。

```json
"binaries": {
  "baseline":  {"path": "engines/before.exe", "sha256": "<64 桁の 16 進>", "size_bytes": 1234567},
  "candidate": {"path": "engines/after.exe",  "sha256": "<64 桁の 16 進>", "size_bytes": 1234567}
}
```

| フィールド | 意味 |
|---|---|
| `path` | `--baseline`・`--candidate` に渡した文字列そのまま（`cli.baseline`・`cli.candidate` と同じ） |
| `sha256` | ファイルの中身の SHA-256（小文字の 16 進）。`sha256sum` や `Get-FileHash` の結果と照合できる |
| `size_bytes` | ハッシュを求めるために読んだバイト数 |

## 順序の入れ替え

固定の `abba` では candidate が常に真ん中の 2 回に入るので、CPU のブーストの減衰など、時間に対して一定の割合では進まない変化が A/B の差に混ざります。`--alternate-rounds` を付けると、局面ごとに 1 ラウンド目は `abba`、2 ラウンド目は `baab`、3 ラウンド目は `abba` … と入れ替えます。

- 入れ替えは a と b のラベルの交換です。`ab` は `ba`、`aab` は `bba` になります（文字列の逆順ではありません）。
- Linux で `--cpus` を使っても、同じラウンドはどの CPU でも同じ順で走ります。
- ラウンドの数が奇数だと、最初の順が 1 回多くなります。
- 既定は固定の順です。以前の計測と比べるときはフラグを付けずに実行します。

### 順序の入れ替えを確かめる手順

本番の計測の前に、同じバイナリ・同じオプションの A/A を、入れ替えありと固定の順の両方で測ります。

- 条件・ラウンドの数・集計の方法を先に決めておき、入れ替えありの各条件の 95% 区間が 0 を含むかを確かめます。
- 0 を含むまで測り直したり、有意になった条件だけを除いたりしないでください。入れ替えは系統的な誤差を減らしますが、有限の標本では、すべての区間が 0 を含むとは限りません。基準に届かなかった計測の結果も残してください。

## DL エンジンを訪問数で比べる

DL エンジンを訪問数を固定して比べるときは、クイックスタートの `--movetime-ms 10000` を `--nodes 4000 --dl-stats` に置き換えます。

- モデルは `--usi-option DNN_Model=model.onnx`、バッチの幅は `--usi-option DNN_Batch_Size=16` で指定します。
- rshogi-dl-usi のスレッド数は、`--threads` ではなく `--usi-option UCT_Threads=N` で指定します。`--threads` はエンジンが `Threads` を持つときに送ります（[オプション](#オプション) の送り方の規則のとおり）。
- 局面には `--positions crates/tools/docs/fixtures/search_only_sentinel_4pos.txt` を使えます。

JSON の `samples[].info.dl` と `summary.baseline.dl`・`summary.candidate.dl` に次の値を出します。

| フィールド | 意味 |
|---|---|
| `nn_calls` | 推論の回数 |
| `nn_positions` | 実際に推論した行数。幅 1 のエンジンの出力では推論の回数を行数として数える |
| `cache_hits` | キャッシュに当たった数 |
| `memory_full_runs` | メモリの上限に達した探索の数 |
| `mean_batch` | 総行数 ÷ 総推論回数。推論が 0 回なら `null` |

## 計測の方式

| OS | 方式 | 権限 |
|---|---|---|
| Linux | `perf stat --control` で探索している区間だけカウンタを有効にする（`--perf-events`） | `perf_event_paranoid` が許す範囲 |
| Windows | ETW の NT Kernel Logger の CSwitch イベントに PMC を添え、対象スレッドの実行の区切りごとに差分を足し合わせる（`--pmc-sources`） | 管理者権限が必須。Hyper-V や VBS と同時に使える |

### Windows の計測区間

- 計測する区間は、`position` と `go` を送る直前から `bestmove` を受け取った直後までです（QPC で測る）。区間の境目をまたぐ実行の区切りは、重なった割合で按分します。
- ETW のセッションとイベントを読む処理は、1 回の実行（エンジンの起動から終了まで）ごとに作り直します。エンジンが終わった後にセッションを止め、イベントを読む処理（`ProcessTrace`）が自然に終わるのを待ってから集計します。止める前に読み切ろうとすると、`bestmove` 時の最後の切り替えイベントが届かず、区間の大半が欠けることがあるためです。
- NT Kernel Logger のセッションが既にあれば、止めてから始めます（標準出力に知らせます）。前回の異常終了で残ったものだけでなく、他のツール（xperf や wpr など）が使っているセッションも止めます。

### Windows で計測をやめる条件

次のどれかを検出した実行は値を採らず、エラーで終わります。少なく測った値を正常な値として返さないためです。

| 条件 | 意味 |
|---|---|
| 最後の区切りが届かない（`unclosed_target_slices`） | イベントを読み終えた後も、対象スレッドが走ったままの CPU がある。`bestmove` のときの切り替えのイベントが届いていない |
| 切り替えのつながりの不一致（`chain_breaks_target`） | 前回切り替わって入ったスレッドと今回切り替わって出たスレッドが違う、または時刻が逆転している。対象スレッドが関わる区間でだけ数える |
| PMC の欠け（`pmc_gaps_target`） | 対象の区切りの両端のどちらかの切り替えに PMC が付いていない |
| スレッド ID の再利用（`tid_reuse_target`） | 探索の準備や終了の処理を含む 1 回の実行の間に、対象のスレッド ID が別のプロセスのスレッドに再利用された。イベントの届く順によっては元のスレッドと区別できないので、その実行をまるごと拒否する |
| カウンタの巻き戻り（`regressed_switches`） | 対象の区切りの終わりで、どれかの PMC の値が始まりより小さい。差分を割り当てられないため、他の区切りが正常でも合計が少なくなる |
| 読み終わらない | セッションを止めてから 15 秒以内に `ProcessTrace` が自然に終わらない。この場合は `CloseTrace` を呼び、さらに 5 秒以内にも終わらなければ切り離す |
| イベントの取りこぼし | セッションの統計の `EventsLost` か `RealTimeBuffersLost` が、エンジンの起動前からセッションを止めるまでの間に増えた |
