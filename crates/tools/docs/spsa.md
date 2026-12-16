# spsa — 対局結果からエンジンのパラメータを調整する

USI エンジンの複数の設定値を同時に少しずつ変え、対局の勝敗から次の値を決めます。同じ開始局面で先後を入れ替えた 2 局を 1 組（ペア）とし、現在値 θ にランダムな向きの変化（摂動）を加えた側を plus、逆に動かした側を minus と呼びます。初回のビルドや対局数の決め方は [運用手順](spsa_runbook.md) を参照してください。

## クイックスタート

リポジトリのルートで、評価関数と開始局面集を手元のファイルに合わせて実行します。ここでは LMR（Late Move Reductions）の定数を調整します。

```bash
mkdir -p spsa_params
./target/release/generate_spsa_params --output spsa_params/lmr-base.params
RUN_DIR="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_lmr"
./target/release/spsa --run-dir "$RUN_DIR" --init-from spsa_params/lmr-base.params \
  --engine-path ./target/release/rshogi-usi --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin" \
  --startpos-file openings.txt --active-only-regex '^SPSA_LMR_' \
  --total-pairs 6400 --batch-pairs 32 --concurrency 8 --seed 1
```

- 起点の `.params` と作業先の `--run-dir` を分け、どちらにも新しいパスを使います。開始局面集を省くと、単一局面での対局に偏ります。
- エンジンの隣に `engine_options.txt` があると起動できません。`SPSA_*` を USI で公開するビルドを使ってください。
- 標準エラー出力で対象数を、`stats.csv` で更新量を確認します。中断後は `RUN_DIR` を作り直さず、同じコマンドに `--resume` を足します。完了した値は `final.params` にあります。

## オプション

### 開始と再開

| オプション | デフォルト | 説明 |
|---|---|---|
| `--run-dir DIR` | — | 実行ごとの保存先。`--worker-stdio` 以外は必須。無ければ作る |
| `--init-from PATH` | — | 新規実行の起点。batch の再開時には初期値との差を調べる。async の再開時は読まない |
| `--assume-c-end-r-end` | off | [形式宣言の無い入力](#既存ファイルの利用) の列 6・7 を確認済みとして使う |
| `--resume` | off | 保存した状態から続ける。`--force-init`、`--use-existing-state-as-init` と排他 |
| `--verify-resume` | off | async で `--resume` が必要。`--worker-stdio` と排他。対局せずに写しを照合し、CSV を再生成する |
| `--force-init` | off | 既存の `state.params` を `--init-from` で置き換え、成果物を消して始める。両ファイルが必要 |
| `--use-existing-state-as-init` | off | 既存の `state.params` を起点に新規実行する。`--init-from`・`--resume`・`--force-init` と排他 |
| `--force-unlock` | off | 残った `.lock` を削除して取得し直す。記載のホスト・PID・開始時刻で終了を確認したときだけ使う |
| `--force-schedule` | off | batch の再開時に組数や更新係数の違いを許す。進捗の整合性は検査する |
| `--strict-init-check` | off | batch の `--resume --init-from PATH` で、両方にある名前について初期値との差を診断する。通常は結果を表示して続行する。指定すると、差の絶対値を初期値側の `c_end`（正でなければ 1）で割った値の中央値が 0.5 以上、または最大値が 5 以上で停止する。名前の不一致は警告のみで、共通の名前がなければ中央値も最大値も 0 になる |

### 更新と停止

| オプション | デフォルト | 説明 |
|---|---|---|
| `--dispatch MODE` | `batch` | `batch` は同じ摂動で複数組を指してから更新、`async` は組ごとに独立の摂動で指し、遅れの制約を満たす結果から受信順に更新 |
| `--total-pairs N` | — | 目標の組数（正の `u32`）。旧指定と worker を除き必須。対局番号も `u32` なので、全 2N 局を完走できるのは 2,147,483,647 組まで |
| `--batch-pairs B` | — | batch 専用。1 回の更新に使う組数（1 以上、省略時 8） |
| `--active-only-regex REGEX` | — | 調整対象を変換前の名前で絞る。対象が 0 件ならエラー。対象外の有効な値も固定して送る |
| `--seed N` | — | 乱数の種（符号なし 64 ビット）。省略時はランダム。ただし async の再開時は省略すると保存値を使い、異なる値を指定するとエラーになる |
| `--mobility X` | `1.0` | 更新量全体に掛ける倍率（有限値） |
| `--a-ratio X` | `0.1` | 学習率の計算で総組数に掛けて A を求める係数（0 以上） |
| `--alpha X` | `0.602` | 学習率 a_k の減衰指数（正） |
| `--gamma X` | `0.101` | 摂動幅 c_k の減衰指数（正） |
| `--early-stop-avg-abs-update-threshold X` | — | batch 専用。更新量の絶対値の平均の上限（0 以上） |
| `--early-stop-result-variance-threshold X` | — | batch 専用。勝敗和の絶対値を組数で割った値の上限（0 以上、指標は 0〜2） |
| `--early-stop-patience N` | — | batch 専用。両指標がそれぞれの閾値以下になる状態が N バッチ続くと停止。再開時は 0 から数え直す。両閾値と正の回数を一緒に指定。無効時は両閾値を省き、回数も省くか 0 |

指数、比率、倍率、早期停止の閾値は有限値を指定します。

### エンジンと対局条件

| オプション | デフォルト | 説明 |
|---|---|---|
| `--engine-path PATH` | — | USI エンジン。省略時は `target/release/rshogi-usi`、次に `target/debug/rshogi-usi` を探す。Windows では `.exe` 付きのファイルを自動検出しないため、`--engine-path ./target/release/rshogi-usi.exe` のように明示する |
| `--engine-args ARG...` | — | エンジンの起動引数。複数可。ハイフンで始まる引数には `--engine-args=--spsa-net-spec` のように `=` を使う |
| `--usi-option Name=Value...` | — | 追加の USI オプション。複数指定可。時間管理の既定値より優先 |
| `--engine-param-mapping PATH` | — | 名前と符号を変換する TOML。対応の無い項目は送信・摂動・更新から除く |
| `--concurrency N` | `1` | 並列数（1 以上）。batch は局数、async は組数。分散時は各 worker で指定 |
| `--cpu-affinity MODE` | Linux は `numa`、他は `off` | `numa` は Linux 専用で、同じ NUMA ノード内の CPU に固定する。Linux 以外では OS に任せる `off` を使う |
| `--threads N` | `1` | エンジンの Threads（1 以上） |
| `--hash-mb N` | `256` | Hash / USI_Hash（MiB） |
| `--engine-retries N` | `1` | 通信・起動・初期化の失敗時の追加試行数。0 で追加なし。分散時は各 worker の起動コマンドで指定 |
| `--startpos-file PATH` | — | 1 行 1 局面の開始局面集。`--sfen` と排他 |
| `--require-startpos-file` | off | `--startpos-file` が無ければ `--sfen` があってもエラー |
| `--sfen STR` | — | 単一の開始局面（position 行または SFEN）。`--startpos-file` と排他 |
| `--random-startpos BOOL` | `true` | `true` なら抽選、`false` なら順番に選ぶ |
| `--byoyomi MS` | `1000` | 1 手の秒読み（ミリ秒）。`--btime` か `--nodes` があれば使わない |
| `--btime MS` | — | Fischer の持ち時間（ミリ秒）。`--nodes` が優先 |
| `--binc MS` | `0` | `--btime` のときの 1 手の加算（ミリ秒） |
| `--nodes N` | — | 全スレッド合計のノード数で制限する |
| `--nodes-timeout-ms MS` | `600000` | `--nodes` の 1 手の期限（ミリ秒、1 以上）。10 分は未較正の初期値 |
| `--max-moves N` | `320` | 引き分けにする総手数。開始済み手数（開始手順を適用した後の SFEN の手数欄 − 1、下限 0）が N 以上なら起動時にエラー |
| `--timeout-margin-ms MS` | `1000` | 時間切れ判定や応答回収の猶予（ミリ秒）。NPS による補正の対象外 |
### 非同期更新と分散実行

次の設定は `--dispatch async` で使います。別の機械で起動する `--worker-stdio` には `--dispatch async` を付ける必要はありません。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--max-lag L` | — | 割り当てから適用までにほかの組を更新できる回数（1 以上）。省略時は並列数（分散時は参加枠の合計）の 4 倍。再開時は変更不可 |
| `--max-pair-attempts N` | — | 1 組の失敗回数の上限（1 以上、省略時 3） |
| `--snapshot-interval N` | — | 前回の保存から N 組以上を適用すると状態を保存（N は 1 以上、既定は 64）。保留結果をまとめて適用すると N 組を超えることがある |
| `--max-timeout-rate R` | — | 時間切れの局の割合の上限（0〜1、省略時 0.005） |
| `--timeout-rate-min-games N` | — | 時間切れの割合の分母の下限（0 以上、省略時 1000 局） |
| `--adjudicate-agreement movecount=N,score=X` | — | 両側がそれぞれ N 手続けて同じ側の優勢を示したら裁定する（N は 1〜4,294,967,295、X は 1〜2,147,483,647 cp） |
| `--nps-scaling` | off | Fischer 専用。`--btime` が必要。`--nodes`、`--usi-option Threads=...` と排他。実測 NPS で持ち時間と加算を補正 |
| `--reference-nps N` | — | `--nps-scaling` が必要。基準 NPS（正、省略時 350000）。全枠を同時に動かしたときの 1 スレッドあたりの値 |
| `--min-nps-ratio R` | — | `--nps-scaling` が必要。実測 NPS が基準の R 倍未満の機械を除く（0〜1、省略時 0.5） |
| `--remote-worker CMD` | — | Unix の管理側専用。`--worker-stdio` と排他。`sh -c` で起動する worker のコマンド。複数可。指定時は手元で対局しない |
| `--worker-stdio` | off | 標準入力で組を受け、標準出力に結果を返す。`--verify-resume`・`--remote-worker` と排他 |
| `--remote-timeout-sec S` | — | `--remote-worker` が必要。worker から何も届かないときに切断とみなす秒数（60 以上、省略時 300） |
| `--allow-worker-engine-sha256 SHA` | — | `--remote-worker` が必要。別ビルドのエンジンを worker に許す SHA-256。複数可 |

### 保存先と記録

| オプション | デフォルト | 説明 |
|---|---|---|
| `--meta-file PATH` | — | batch 専用。再開情報の保存先（省略時は作業先の `meta.json`） |
| `--stats-csv PATH` | — | batch 専用。統計の保存先（省略時は作業先の `stats.csv`） |
| `--no-stats-csv` | off | 統計の CSV を書かない |
| `--param-values-csv PATH` | — | batch 専用。値の履歴の保存先（省略時は作業先の `values.csv`） |
| `--no-param-values-csv` | off | 値の履歴の CSV を書かない |
| `--no-game-records` | off | `games.jsonl` と `batches.jsonl` を書かない。再開時に切り替えられない |

### 互換性のための指定

| オプション | デフォルト | 説明 |
|---|---|---|
| `--games-per-iteration G` | — | batch 専用の旧指定。2 以上の偶数。`--iterations` が必要で `--total-pairs` と排他。`--batch-pairs` に優先して G/2 組ずつ更新 |
| `--iterations I` | — | batch 専用の旧指定。1 以上。`--games-per-iteration` が必要で `--total-pairs` と排他。警告を出して総組数を G×I/2 に換算（積は u32 の範囲内） |
| `--seeds LIST` | — | 廃止。通常実行では指定するとエラー。`--worker-stdio` では無視する。複数の seed を試すには `--seed` と保存先を変えて別々に実行する |
| `--parallel-seeds` | off | 廃止。通常実行では指定するとエラー。`--worker-stdio` では無視する |

## 更新方式を選ぶ

| 方式 | 1 回の更新 | 向いている用途 |
|---|---|---|
| `batch` | 同じ向きで B 組を指し、全局が終わってから 1 回更新 | まとめて結果を見たいときや早期停止を使うとき |
| `async` | 1 組ずつ向きを決め、割り当て時の係数で更新。保留中の結果を後着の結果が追い越すことがあり、更新順は `journal.jsonl` の `accept` 順 | 主効果の測定、別の機械との分担、NPS による時計の補正 |

非同期では、先に進める組数に上限を設け、失敗した組は指し直します。再開には更新記録（journal）と状態の写し（snapshot）を使います。[非同期の運用](spsa_runbook.md#非同期で更新する) を参照してください。

## 入力形式

パラメータ行の前に形式宣言を 1 回だけ置きます。列は `name,type,value,min,max,c_end,r_end` の順です。

```text
# spsa-format: c-end-r-end-v1
name,int,10,0,100,5,0.002
```

`value` は現在値、`min` と `max` は下限と上限、`c_end` は終端の摂動幅、`r_end` は終端の学習率係数です。空行、`#` のコメント行、行末の `//` コメント、調整にも送信にも使わない行の `[[NOT USED]]` を使えます。更新時に書き出す `state.params` と正常完了時の `final.params` には形式宣言が付きます。batch で形式宣言のない起点を `--assume-c-end-r-end` で受け入れた場合、最初の更新まで `state.params` に形式宣言はありません。

| type | 摂動した値の送り方 |
|---|---|
| `int` | 確率的に整数に丸める |
| `bool` | USI の check 型用。`min=0`・`max=1` に限る。整数と同じように丸め、0 / 1 を受け付けないエンジンにも通るよう `false` / `true` で送る |
| その他 | 実数として小数点以下 6 桁で送る |

調整対象の `bool` で `c_end>=0.5` とし、`r_end=0` などで現在値を `0.5` に保つと、どの組でも一方が `true`、もう一方が `false` になります。正規表現で調整対象から外した場合、現在値が `0.5` なら両側とも `true` になります。

同じ名前の行や、番号の先頭のゼロだけが違うなど同じ NNUE 係数を表す行があると、元の行番号を示して拒否します。`[[NOT USED]]` も検査します。後の値を採用したり足し合わせたりしないので、意図した 1 行に整理してください。対応表を使う場合は送信する行の変換先も検査し、符号反転の有無にかかわらず同じ係数に重なると対局前に止まります。

### 既存ファイルの利用

宣言が無い、未知の宣言がある、宣言が重複する、パラメータ行の後に宣言がある場合は拒否します。旧形式の `step,delta` でも列 7 が小さい場合があるので、数値からの自動判別や補正はしません。

- 列 6・7 が `c_end,r_end` だと確認できた未宣言の `--init-from` と既存の `state.params` に限り、`--assume-c-end-r-end` を使えます。未知・旧形式の宣言は上書きせず、元の入力や数値も変更しません。
- batch の再開時は `state.params` と `meta.json` を手で直さず、`--resume --assume-c-end-r-end` を使います。ハッシュと更新条件の検査は有効です。次の保存時に宣言が付き、ハッシュも更新されます。
- `step,delta` なら新しい起点に値の列だけ移し、摂動幅と学習率を設計し直して新規に始めます。[形式と移行](spsa_runbook.md#7-params-ファイルの形式と移行) を参照してください。

### 摂動だけを掛けて主効果を測る

`r_end=0` の行は学習率が 0 なので θ が動きません。全対象をこの設定で `--dispatch async` で実行し、[spsa_main_effects](spsa_main_effects.md) で各項目の主効果（有効・無効の差や係数 1 単位あたりの勝敗の変化）と区間をまとめて求めます。

```text
# spsa-format: c-end-r-end-v1
UCI_LimitStrength,bool,0.5,0,1,0.5,0
UseEvalHash,bool,0.5,0,1,0.5,0
```

- 両方の設定を公開するエンジンでの例です。batch では独立な摂動の数がバッチ数に限られます。
- 交互作用は推定しません。組み合わせで効果が決まる設定は外すか 1 項目にまとめ、有望なものは通常の対局（SPRT など）で個別に確かめます。
- `bool` を含む `final.params` などは、`tournament --engine-params-file` のように整数と実数しか扱わないツールには渡さないでください。`0.5` などがそのまま送られます。

## 出力の読み方

batch では、標準エラー出力の `=== SPSA Startup Summary ===` で開始方法、初回起動時の `state.params` と起点（指定時）の SHA-256、対象数、対象の先頭 5 件の値などを確かめます。再開時も初回のハッシュを表示します。現在の `state.params` の照合には再開情報の `current_params_sha256` を使います。対局の進み、更新結果、早期停止も標準エラー出力です。ログを残すにはコマンド末尾に `2>&1 | tee log.txt` を付けます。CSV はファイルに出力します。

### 作業先のファイル

| ファイル | 役割 | 保存先の指定 |
|---|---|---|
| `<run-dir>/state.params` | 現在値。batch では更新ごとに上書きし、再開時に読む。更新時は整数項目も `42.000000` のように小数点以下 6 桁で保存する | — |
| `<run-dir>/final.params` | 正常完了時の確定スナップショット (`tune.py apply` 用) | — |
| `<run-dir>/meta.json` | resume 用メタデータ | `--meta-file` |
| `<run-dir>/values.csv` | batch ごとのパラメータ値履歴 | `--param-values-csv` |
| `<run-dir>/stats.csv` | batch ごとの対局統計 (1 batch = 1 行) | `--stats-csv` |
| `<run-dir>/games.jsonl` | 確定した局の棋譜 (1 局 1 行、追記のみ) | — |
| `<run-dir>/batches.jsonl` | batch ごとの摂動 (1 batch 1 行、追記のみ) | — |
| `<run-dir>/.lock` | 同 run-dir の二重起動を防ぐロック | — |

`--dispatch async` では `state.params` は最新の保存値の表示用です。`batches.jsonl` は作らず、[更新記録と状態の写し](spsa_runbook.md#非同期の再開と写しの照合) が加わります。

### batch の統計と値の履歴

`stats.csv` は 1 バッチ 1 行です。

| 列 | 意味 |
|---|---|
| `iteration` | 1 から数えたバッチ番号 |
| `batch_pairs` | 指した組数。最終バッチだけ端数になり得る |
| `plus_wins` / `minus_wins` / `draws` | + 摂動側 / - 摂動側 / 引き分けの局数 |
| `raw_result` | plus の勝敗和。各局の勝ちが +1、引き分けが 0、負けが −1 で、1 組は −2〜+2 |
| `active_params` | 摂動を加えたパラメータ数 |
| `avg_abs_shift` | 対象の摂動幅の絶対値の平均（c_k に依存） |
| `updated_params` | 調整対象のうち `c_end` の絶対値が `f64::EPSILON` を超える項目数。範囲に収めて更新量が 0 になる場合も含む |
| `avg_abs_update` / `max_abs_update` | 範囲に収めた後の更新量の絶対値の平均と最大 |
| `total_games` | これまでの累積対局数 |

`values.csv` は先頭の `iteration` に続いて 1 列 1 パラメータを並べる横持ち形式です。新規実行では先頭のデータ行 `0,...` が初期値で、その後は 1 バッチ 1 行ずつ記録します。再開時は追記するので初期値は重複しません。整数のパラメータも現在値は `42.000000` のように小数で保存します。個々の値の推移はこのファイルから移動平均を取って描きます。

### async の統計と値の履歴

`stats.csv` は 1 回の更新につき 1 行で、適用順です。次の見出しは読みやすいように折り返しています。

```
completed_pairs,pair_id,attempt,dispatch_k,lag,result,
g1_plus_is_black,g1_outcome,g1_reason,g1_plies,g2_plus_is_black,g2_outcome,g2_reason,g2_plies,
active_params,avg_abs_shift,updated_params,avg_abs_update,max_abs_update
```

`result` は 2 局の勝敗和（−2〜+2）です。`g*_outcome` は plus を基準に `plus_win` / `minus_win` / `draw` で記録するので、合計が 0 でも 2 引き分けと 1 勝 1 敗を区別できます。`values.csv` は `completed_pairs` に各パラメータの値が続き、0 行目は初期値です。どちらも再開時に journal から作り直します。`spsa_stats_to_plot_csv` は 1 行を 1 組（2 局）として扱います。

async の 1 局あたりの勝敗和（`score_rate = result / 2`、−1〜1）を 16 組の移動平均で見る例です。[spsa_stats_to_plot_csv](spsa_stats_to_plot_csv.md) には async の統計か対応する旧形式の統計を渡します。現在の batch の見出しや `values.csv` には対応していません。

この例では、`RUN_DIR` を冒頭の batch の保存先から、async で実行した作業先に変更してください。

```bash
cargo run --release -p tools --bin spsa_stats_to_plot_csv -- \
  "${RUN_DIR}/stats.csv" \
  --output-csv "${RUN_DIR}/stats.plot.csv" \
  --window 16
```

## 棋譜と摂動の記録

既定では確定した結果の全局を `games.jsonl` に、batch では摂動も `batches.jsonl` に追記します。`--no-game-records` で両方を止められます。記録の有無は再開情報に保存し、欠落を防ぐため再開時の切り替えを拒否します。

記録設定の無い古い batch の再開情報（v3 を含む）では、既定で再開後のバッチから記録します。すでにどちらかのファイルに内容があれば記録ありとみなし、`--no-game-records` での再開を拒否します。

### games.jsonl

1 局 1 行です。120 手で評価値・深さ・ノード数を含む場合、1 局およそ 3〜5 KB です。通信障害で捨てた試行の棋譜は、第 2 局で失敗した組の第 1 局も含めて書きません。

| 項目 | 意味 |
|---|---|
| `schema` / `version` | `"spsa_game"` / `1` |
| `mode` | `"batch"` / `"async"` |
| `pair_id` | 実行全体での組の番号 (0 始まり) |
| `pair_slot` | 0 = plus が先手の局、1 = plus が後手の局 |
| `attempt` | async のみ。journal の `dispatch` / `received` の attempt |
| `iteration` | batch のみ。batch 番号 (1 始まり) |
| `dispatch_k` | async のみ。係数 (c_k, r_k) を決めた時点の完了組数 |
| `game_id` | 対局処理内部の対局番号（1 始まり）。USI コマンドには含まれない |
| `plus_is_black` | plus 側が先手か |
| `startpos_idx` | 開始局面ファイルを読み込んだ並びでの番号 |
| `startpos_sfen` | 開始局面ファイルの手順を適用した後の SFEN。`moves` はこの局面から指す |
| `outcome` | `black_win` / `white_win` / `draw` |
| `plus_score` | plus 視点の 1 / 0 / -1 |
| `reason` | 終局理由 (`resign` / `win` / `timeout` / `illegal_move` / `no_bestmove` / `max_moves` / 千日手系 / `adjudication_agreement`) |
| `plies` | 下の配列の長さ |
| `retries` | batch はその局の再試行回数。async は成功した `attempt` 内で組全体を再試行した回数を両局に記録し、失敗した `attempt` の分は含めない |
| `moves` | 指し手 (USI) |
| `elapsed_ms` | 各手の消費時間 (spsa 側の計測) |
| `score_cp` / `score_mate` | 各手を探索したエンジンの USI `score` を符号変換せずに記録。報告がない手は両方 `null` |
| `score_bound` | `lowerbound` / `upperbound`。score があって null なら上下界の指定なし |
| `depth` / `nodes` | 探索深さ・ノード数 |

各配列は `moves` と同じ長さで、添字 i が i+1 手目に対応します。`score_cp` 以降は全要素が `null` なら列を省くので、長さ `plies` の `null` の配列として読んでください。

- 評価値、深さ、ノード数は主変化の `info` で各項目を最後に受け取った値です。同じ行の値とは限りません。距離の無い `score mate +` / `-` は `score_cp` も `score_mate` も `null` です。rshogi は距離付きで出します。
- `moves` の末尾には `resign` / `win` / `illegal` / `none` / `timeout` も入ります。終局理由が `timeout` のとき、`bestmove` が返らなければ末尾は `timeout` です。指し手が返っていても、その手は盤面に適用していません。
- 項目名は tournament の result 行に合わせていますが、JSONL の形式が違うので [analyze_selfplay](analyze_selfplay.md) には渡せません。

### 摂動と対局結果を対応付ける

batch の `batches.jsonl` は 1 バッチ 1 行（`schema` は `spsa_batch`、`version` は 1）です。`iteration`・`batch_pairs`・`k_pair_start`（係数を決めた時点の完了組数）に続き、対象を入力順に並べた `params`（名前）・`c_k`・`r_k`・`flip`（±1）・`plus`・`minus` があります。`c_end=0` の項目では `r_k` 配列の該当要素は `null` で、更新量は 0 です。両側の値は丸めと範囲の制限を施した後、名前と符号を変換する前の値で、送信時と同じ精度です。`plus`・`minus` は数値の配列で、bool も数値の `0` / `1` で記録します。

async では別ファイルを作りません。`journal.jsonl` を次のように読みます。

- `dispatch` の `flips`・`plus`・`minus` は `snapshots/snapshot-000000.json` の `definitions` から `active` だけを保存順に抜いた並びです。`flips` は `+` と `-` を並べた文字列、`plus`・`minus` は数値を表す文字列の配列です。`dispatch_k` と再開情報の更新条件、初期状態の `c_end`・`r_end` から [係数を計算](spsa_runbook.md#摂動幅と学習率を決める) できます。
- `received` の `games[]` には `plus_is_black`・`plus_score`・`reason`・`plies` と、先手・後手の順に合計した `elapsed_ms`・`nodes` が入ります。
- `--nps-scaling` を使うと `dispatch` に確定した時計 `clock`、`calibration` 行に [NPS の測定結果](spsa_runbook.md#172-時計の決め方と記録) が入ります。

### 書き込みの順序

- batch は全局が終わった時点で全局の棋譜と摂動 1 行を書き、両ファイルの書き込みをフラッシュし、`sync_data()` でデータを同期してから統計 → 現在値 → 値の履歴 → 再開情報の順に保存します。途中で止まったバッチは書きません。
- async は実行中の試行の 2 局がそろうと、棋譜 2 行を書き、書き込みをフラッシュし、`sync_data()` でデータを同期してから `received` を書きます。`duplicate` は記録する棋譜から除きます。棋譜の書き込みに失敗すると `received` も snapshot も書かずに終わります。

どちらも確定より先に棋譜を保存するので、確定済みの棋譜が欠けない一方で、障害時には未確定の行が残ります。追記転送で回収できるよう既存の行は消しません。

### 重複と未確定の行を除く

1. 改行で終わらない行と JSON として読めない行を捨てます。再開時は書きかけの末尾に改行だけを補うので、次の行とはつながりません。
2. async は `received` のある組だけを使い、試行番号が一致する `(pair_id, attempt, pair_slot)` ごとに最後の行を採ります。`plus_is_black`・`plus_score`・`reason`・`plies` は `received` の `games` と一致します。θ に反映した組だけを見るには `accept` も必要です。`received` の前に止まると再開後に試行番号が上がり、元の行は残ります。
3. batch は `(pair_id, pair_slot)` ごとに最後の行を採り、`pair_id < meta.completed_pairs` に絞ります。摂動は `k_pair_start` ごとに最後の行を採り、`k_pair_start + batch_pairs <= meta.completed_pairs` に絞ります。組番号は `k_pair_start` から振るため全体で 0 から連続します。指し直しで開始局面や確定値が変わっても、`--force-schedule` で組数が変わっても、表示用の `iteration` では重複を判定しません。
4. 確定した組の 2 行がそろわなければ、回収中なら未回収、最終確認では異常です。通常の async の再開時は `received` ごとに確認し、欠落を警告して続けます。

## 作業先の写しを照合する

async の `--resume --verify-resume` では、再開情報と引数、journal の再生結果と snapshot のビット単位の一致を確かめます。分散実行でも worker は起動せず、journal も変更しません。出力を有効にした CSV は作り直すので、必ず [写し先](spsa_runbook.md#非同期の再開と写しの照合) を `--run-dir` にします。棋譜の欠落はこの照合では調べません。

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| `engine_options.txt` があると起動時に止まる | 別の機械の worker も含め、隣にこのファイルが無いエンジンを使う。ファイルで `SPSA_*` を固定すると対局ごとの指定が無視され、再開時の照合にも入らない |
| `engine does not advertise USI option` | `usi` の一覧で変換後の名前を確認する。固定して送る項目も検査する。`RSHOGI_EMBED_SPSA_PARAMS` で値を焼き込むと `SPSA_*` を公開しないので、焼き込まずにビルドする |
| `--force-init` で入力エラーになる | 起点の全行と対応表を確認する。空の入力、非有限値、数値の構文・範囲の誤り、名前や変換先の重複は、現在値・再開情報（`--meta-file` を含む）・CSV・最終値を変更する前に拒否する |

送信対象の名前が 1 つでも公開されていなければ、その対局を始める前にエラーで停止します。ただし、オプションを 1 つも公開しないエンジンでは対応を判別できないため、全項目を送ります。

## 関連資料

- [調整を始めてから結果を採用するまで](spsa_runbook.md)
- [探索パラメータの一覧と更新の詳細](spsa-internals.md)
