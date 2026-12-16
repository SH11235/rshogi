# job-interface — GUI やスクリプトからツールを呼ぶ

ツールを子プロセスとして起動し、引数の一覧と検証結果を標準出力の JSON で受け取れます。実行中はファイルを使って進みを読み、処理の区切りで止められます。

## クイックスタート

```bash
cargo build --release -p tools --bin shuffle_psv
tool=./target/release/shuffle_psv
data="$SHOGI_DATA/teachers"
job=$(mktemp -d ./shuffle-job.XXXXXXXX)

# 引数の定義を取得し、実行する条件を確かめる
"$tool" --describe-json
"$tool" --input "$data/data.psv" --output "$data/shuffled.psv" --chunk-size 10000000 --validate-only

# 検証結果と出力先を確認してから起動する
"$tool" --input "$data/data.psv" --output "$data/shuffled.psv" --chunk-size 10000000 \
  --job-status-file "$job/status.json" --job-stop-file "$job/stop"
```

- `SHOGI_DATA` を設定し、入力の `data.psv` を用意します。`ok: true` でも既存の出力を置き換えることがあるので、`plan.outputs` を確認してください。
- 状態と停止要求には実行ごとに専用のディレクトリを使います。呼び出し側は `status.json` を読み、止めたいときに空の `stop` を作ります。起動時に既にあると、すぐに停止要求として扱われます。
- 終了コードが 0 でも途中で止まっていることがあります。完了したかは `state` が `finished` のときの `outcome` で判断します。

## オプション

対応するツールは `tournament`、`analyze_selfplay`、`gensfen`、`rescore_psv`、`shuffle_psv`、`split_psv`、`merge_psv`、`validate_psv`、`psv_profile`、`filter_teacher_data`、`psv_dedup`、`preprocess_psv` です。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--describe-json` | off | 単独で指定する。引数定義の JSON を 1 つ標準出力に出して終了コード 0 で終わる |
| `--validate-only` | off | 通常の引数に加える。検証結果の JSON を 1 つ標準出力に出す。出力やディレクトリは作らない |
| `--job-status-file PATH` | — | 実行中の状態を JSON で書き出す。入力・出力・一時ディレクトリ・停止要求と別の場所を指定する |
| `--job-stop-file PATH` | — | ファイルが現れたら 1 回目の Ctrl-C と同じ停止処理に入る。入力・出力・一時ディレクトリ・状態ファイルと別の場所を指定する |

4 つの引数は `--help` には出ません。コマンドラインに 4 つのどれも無い実行は、ツールの元の
引数定義だけで解釈するので、動き（引数の解釈とエラーの文面、標準出力、標準エラー、終了コード、
出力ファイル）は変わりません。

## JSON の読み方

- 鍵は snake_case で、省略しません。値が無いときは `null`（配列は `[]`、表は `{}`）です。
- どの JSON も `schema`（形式の番号、今は 1）を持ちます。読む側は、知らない鍵を無視してください。
- パスは絶対パス、時刻は UTC の RFC 3339（`2026-01-02T03:04:05Z`）です。

## 引数定義の書き出し（`--describe-json`）

この引数 1 つだけで呼んだときに働きます。ほかの引数と一緒に書くとエラーになります。
ファイルにもエンジンにも触れません。

```bash
shuffle_psv --describe-json
```

```jsonc
{
  "schema": 1,
  "tool": "shuffle_psv",              // 実行ファイルの名前
  "package_version": "0.1.0",
  "build": {
    "commit": null,                   // build 時の環境変数 RSHOGI_BUILD_COMMIT。無ければ null
    "features": ["nnue-arch", "dlshogi-onnx"]         // 有効な Cargo feature のうち、使える機能を左右するもの
  },
  "capabilities": {
    "validate_only": true,
    "job_status_file": true,
    "job_stop_file": true,
    "resume": { "mode": "none", "args": [] }
  },
  "command": {
    "name": "shuffle_psv",
    "about": "…",
    "long_about": null,
    "args": [ /* 引数。位置引数も含む。--help と --version は載せない */ ],
    "subcommands": [],
    "subcommand_required": false
  }
}
```

`capabilities.resume.mode` は途中で止まった実行の続け方です。`none` は続きから実行できない、
`flag` は `args` にある識別子に対応する引数を足して同じ出力先で実行すると続きから動く、`rerun` は同じ引数で
もう一度実行すると済んだ分を飛ばす、を表します。

次は 1 つの引数の定義です。

```jsonc
{
  "id": "chunk_size",                 // 引数の識別子
  "long": "chunk-size",               // 無ければ null
  "short": null,
  "positional": false,
  "index": null,                      // 位置引数なら 1 始まり
  "help": "…",
  "long_help": null,
  "value": {
    "kind": "int",                    // flag | bool | int | float | string | path | enum
    "min_values": 1,                  // 引数を 1 回書くときの値の数
    "max_values": 1,                  // null は上限なし
    "repeatable": false,              // 引数自体を何度も書けるか
    "default_missing": null,          // 値を省いて書いたときの値
    "delimiter": null,                // 1 つの値を分ける文字
    "possible_values": [],            // enum のとき [{ "name": "random", "help": "…" }]
    "range": { "min": 0.0, "max": null }
  },
  "required": false,
  "default": ["0"],                   // 既定値。無ければ null
  "conflicts_with": [],               // 同時に指定できない引数の id
  "requires": [],                     // 一緒に指定が要る引数の id
  "required_unless": [],              // ここに挙げたどれかがあれば、この引数は無くてよい
  "hidden": false,
  "available": true,                  // この build で使えるか
  "unavailable_reason": null,
  "ui": {
    "role": "plain",
    "file_kinds": [],                 // 拡張子の候補
    "format_hint": null,              // 独自の書式の例
    "unit": "records",
    "section": "basic",
    "dangers": ["loads_all_into_memory"],
    "gui": "allowed"
  }
}
```

- `value.kind` の `flag` は値を取らない引数、`bool` は `true` / `false` を値に取る引数です。
  独自の書式（`INDEX:Name=Value` など）は `string` で、`ui.role` と `ui.format_hint` が意味を補います。
- `conflicts_with`・`requires`・`required_unless` には、ツールが実行時に検査している関係も
  分かる範囲で載ります。`conflicts_with` は関係する両方の引数に載ります。値によって決まる関係
  （特定の値のときだけ排他、など）は載らないので、`--validate-only` で確かめてください。
- `ui.role`: `plain`、`input_file`、`input_dir`、`input_path`、`input_list`、`output_file`、
  `output_dir`、`output_prefix`、`temp_dir`、`engine_executable`、`engine_args`、`nnue_file`、
  `progress_coeff_file`、`startpos_file`、`params_file`、`onnx_model`、`usi_option`、
  `indexed_usi_option`、`indexed_path`、`indexed_value`。
- `ui.unit`: `records`、`bytes`、`mib`、`ms`、`games`、`nodes`、`threads`、`plies`、`cp`、または `null`。
- `ui.section`: `basic`、`io`、`engine`、`time`、`search`、`output`、`advanced`、`job`。
- `ui.dangers`: `deletes_input`、`deletes_recovery_data`、`overwrites_output`、`truncates_output`、
  `removes_lock`、`skips_memory_check`、`memory_grows_with_input`、`loads_all_into_memory`。
- `ui.gui`: `allowed` は画面から指定してよい引数、`blocked` は画面から指定させない引数
  （入力や復旧用のデータを消す、メモリの検査を外す、など。コマンドラインでは使えます）、
  `internal` は呼び出し側のプログラムが自分で付ける引数（この 4 つの入口）です。

## 引数だけの検証（`--validate-only`）

通常の引数に `--validate-only` を足して呼びます（`--` より前に置きます）。通常の実行が最初に
通るのと同じ検査を通し、結果を標準出力に出して終わります。標準エラーには通常の実行と同じ文も
出ます。

```bash
RAYON_NUM_THREADS=1 shuffle_psv --input "$SHOGI_DATA/teachers/data.psv" \
  --output "$SHOGI_DATA/teachers/shuffled.psv" --chunk-size 10000000 --validate-only
```

```jsonc
{
  "schema": 1,
  "ok": true,
  "errors": [],
  "warnings": [
    { "code": "trailing_bytes", "args": ["input"], "message": "…" }
  ],
  "deferred_checks": [
    { "code": "chunk_memory", "message": "…" }
  ],
  "plan": {
    "inputs":  [{ "path": "/path/to/teachers/data.psv", "bytes": 4000000001, "records": 100000000 }],
    "inputs_truncated": false,
    "outputs": [{ "path": "/path/to/teachers/shuffled.psv", "kind": "file", "exists": true, "on_existing": "overwrite" }],
    "temp_dirs": ["/path/to/temp"],
    "estimated_memory_bytes": 408388608,
    "estimated_output_bytes": 4000000000,
    "estimated_temp_bytes": 4000000000
  }
}
```

チャンク方式の `estimated_memory_bytes` は並列数と利用可能メモリによって変わります。この例では 1 億件を 10 チャンクに分け、1 スレッドで処理します。1 チャンク分の 400,000,000 バイトに 8 MiB のバッファを加えた 408,388,608 バイトが見積もりです。

- 終了コードは `ok: true` なら 0、`ok: false` なら 2 です。それ以外の終了コードは、JSON を
  出せなかった失敗です。
- 引数の解釈に失敗したとき（知らない引数、値の形式の誤り、`--help` や `--version` との併用）も
  終了せずに JSON を出します。このとき `errors[].code` は `parse`、`plan` は `null` です。
- `errors[].code`: `parse`、`conflict`、`missing`、`invalid_value`、`input_not_found`、
  `output_conflict`、`unavailable`、`other`。`args` は関係する引数の `id` で、特定できなければ `[]` です。
- 入力が見つからないときは、たとえば `{"code":"input_not_found","args":["input"],"message":"Input file not found: /path/to/teachers/data.psv"}` が `errors` に入ります。
- 検査は最初のエラーで止まります。`errors` に載るのは、通常の実行が最初に出すエラーと、
  検証だけで見る項目（出力先のディレクトリが無い、など実行すれば後で失敗するもの）です。
- `ok: true` は「副作用なしで確かめられる範囲にエラーが無い」の意味です。実行して初めて分かる検査は
  `deferred_checks` に並びます。
- `plan.inputs` は展開した後の入力で、1000 件を超えたら先頭 1000 件だけを載せて
  `inputs_truncated` を `true` にします。`records` は分かるときだけ入ります。
- `plan.outputs` は実行すると書く・置き換える先です。`kind` は `file`、`dir`、`prefix`、
  `on_existing` はもうあるときの動きで、`overwrite`、`refuse`、`resume`、`skip` です。
- 検証は、ディレクトリ・lock・一時ファイルを作りません。既存の出力を変えず、NNUE の重みを読まず、
  エンジンも起動しません。`gensfen`・`rescore_psv`・`preprocess_psv` は内蔵 NNUE のヘッダで振り分けを検査します。`--job-status-file` を一緒に書いても状態ファイルは書きません。

## 状態ファイル（`--job-status-file <PATH>`）

実行中、`<PATH>` に次の JSON を置き換えで書きます（同じディレクトリの一時ファイルに書いてから
rename します）。定期の更新は 1 秒に 1 回までで、段が変わるとき・止まり始めるとき・終わるときは
すぐ書きます。読む側は、読めない・途中までしか無い内容を「まだ無い」として読み直してください。

```jsonc
{
  "schema": 1,
  "seq": 42,                          // 書くたびに 1 増える
  "tool": "tournament",
  "pid": 12345,
  "state": "running",                 // starting | running | stopping | finished
  "outcome": null,                    // finished のとき completed | stopped | failed
  "error": null,                      // failed のとき 1 行の文
  "phase": { "id": "play", "label": "対局", "index": 1, "count": 1 },
  "progress": {
    "completed": 120,
    "total": 400,                     // 分からなければ null。途中で増減することがある
    "skipped": 0,                     // 済みとして飛ばした分。completed に含む
    "unit": "games",                  // games | records | files | chunks | positions
    "rate": 0.82,                     // 1 秒あたりに進めた量。分からなければ null
    "eta_secs": 341                   // 分からなければ null
  },
  "current": null,                    // 今扱っているもの（ファイル名など）
  "message": null,
  "metrics": { "sprt_llr": 1.2 },     // ツール固有の数
  "artifacts": [
    { "role": "game_records", "path": "/path/to/runs/a-vs-b", "complete": false }
  ],
  "resumable": false,
  "updated_at": "2026-01-02T03:04:05Z"
}
```

- `phase` と `progress` は、まだ無いとき `null` です。段が変わると `progress` の単位と数も変わります。
- `outcome`: `completed` は目的を達した、`stopped` は停止要求か Ctrl-C を受けて未完了のまま
  穏やかに止まった、`failed` はそれ以外の失敗です。途中で止めても終了コードが 0 のツールがあるので、
  完了と停止の区別は終了コードでなくここで見てください。終了コード自体は、状態ファイルを指定しても
  変わりません。
- `artifacts[].role`: `output`（主な出力）、`game_records`、`report`、`log`、`partial`（書きかけ）。
  `complete` は「そのファイル・ディレクトリが使える形で確定している」の意味です。最大 50 件です。
- 状態ファイルと停止要求ファイルのパスは、入力・出力先・一時ディレクトリや互いと同じ場所に
  できません。相対パスを絶対パスに直し、既存の部分は `..` やシンボリックリンクを解決して比較します。
  重なりを検出すると、何も書かずにエラーで終わります。ハードリンクで同じファイルに付けた別名は
  検出できないため、指定しないでください。
- 状態ファイルと停止要求ファイルは、ツールが読み書きする場所の外（専用のディレクトリ）に置いてください。
  出力ディレクトリの配下や、引数に書いた入力・出力は断りますが、ツールが実行中に作るファイルの名前を
  全部は調べません。
  `--validate-only` では `errors` に `output_conflict` で載ります。
- 状態ファイルのパスにもうファイルがあるとき、置き換えるのは64 KiB 以下の通常ファイルで、`schema`・`seq`・`tool`・`pid`・`state`・`updated_at` の全項目を持つ JSON だけです。
  それ以外のファイルは残し、警告を出して状態を書かずに処理を続けます。
- 親ディレクトリはあらかじめ作ってください。状態ファイルを書けなくても、ツールは処理を続けます（標準エラーに警告を 1 回出し、次の機会に
  書き直します）。
- 内容が変わらない間は書き直しません（`updated_at` も進みません）。プロセスが生きているかは
  `updated_at` でなくプロセス自体で確かめてください。
- 最後の状態を書かずにプロセスが終わった場合（強制終了、`panic = "abort"` の build での panic など）、
  ファイルには `finished` でない状態が残ります。呼び出し側はプロセスの終了と合わせて判断してください。
- 標準エラーが端末でないときも進みが入ります。

### ツールごとの進みと出力

| ツール | 段 (`phase.id`) | 進みの単位 | そのほか |
|---|---|---|---|
| `shuffle_psv`（インメモリ方式） | `read` → `shuffle` → `write` | `records` | 完了で出力を `output` に載せる。書き出しの途中は `partial` |
| `shuffle_psv`（チャンク方式） | `distribute` → `write` | `records` → `chunks` | 入力を消した後に失敗・中断すると、保全したチャンクのディレクトリを `partial` に載せて `failed` |
| `tournament` | （`nps_bench` →）（`preflight` →）`play` | `games`（有効な対局数 / 目標の対局数） | `metrics` に組ごとの勝敗 `pair.<i>-<j>.wins`・`.losses`・`.draws`・`.games`（[tournament](tournament.md#状態ファイルの勝敗) を参照）。SPRT では `sprt_llr`・`sprt_llr_lower`・`sprt_llr_upper` も。出力ディレクトリを `game_records` に載せ、有効な完走で `complete: true` |
| `psv_dedup` | `dedup` | `records` | `metrics` に `written_records`。停止すると、そこまでの出力を `partial`（`complete: false`）で残す |
| `validate_psv` | `validate` | `records` | `metrics` に `invalid_records`。`--output` があれば完了で `output`、停止では `partial` |
| `psv_profile` | `profile` | `records` | 完了で `--json` の出力を `report` に載せる。停止すると何も書かない |
| `merge_psv` | `merge` | `records` | 完了で出力を `output` に載せる。停止では、そこまで結合した出力を `partial` で残す |
| `split_psv` | `split` | `records` | 出力プレフィックスを 1 件として載せる。停止では最後の shard が途中までで `partial` |
| `analyze_selfplay` | `parse` →（`sprt`） | `files` | 出力ファイルは無い。停止すると集計結果を標準出力に出さない。`--sprt` の `sprt` の段は、集計に採ったファイルだけを数える |
| `filter_teacher_data` | `filter` | `records` | `metrics` に `output_records`。PSV 出力を `output`、統計 JSON を `report` に載せる。停止では両方 `complete: false` |
| `preprocess_psv` | （`load_nnue` →）`process` | `records` | 完了で出力を `output` に載せる。停止では出力を確定せず、何も残さない（終了コード 1） |
| `rescore_psv` | `rescore` | `records`（全ファイルの合計。飛ばしたファイルは `skipped`） | `metrics` に `files_total`・`files_finished`。出力ディレクトリを `output` に載せ、全ファイルを終えると `complete: true`。止めても終了コードは 0 で、`outcome` が `stopped`、`resumable` が `true`（ONNX の既存の出力の照合中に止めたときだけ、Ctrl-C と同じくエラーで終わる） |
| `gensfen` | `generate`（成果物の確定の間は `message` に出す） | `games`（終えた対局数 / 目標の対局数。`--resume` で済んでいた分は `skipped`） | `metrics` に `positions_written`。教師データを `output`、対局の記録を `game_records` に載せ、確定すると `complete: true`。止めても終了コードは 0 で、目標に達していなければ `outcome` が `stopped`、`resumable` が `true` |

`tournament` の `outcome` は、ワーカーが故障した場合や再試行を使い切ったペアがある場合は `failed`（止めた実行でも同じ）、
それ以外の中断は `stopped` です。中断した実行は完成ペアが揃っていても `stopped` にします（`meta.json` の
`run_status` が `interrupted` になり、集計でも完走と区別するため）。NPS の計測やエンジンの起動の確認の
途中で止めたときも `stopped` です。

## 停止要求ファイル（`--job-stop-file <PATH>`）

`<PATH>` にファイルが現れると、Ctrl-C の 1 回目と同じ穏やかな停止を始めます。Ctrl-C を送れない
環境（Windows の子プロセスなど）で、区切りまで待つ停止に使えます。

- ファイルを見る間隔は 250 ms です（状態ファイルの書き出しを待ちません）。これは気付くまでの時間で、止まり終わるまでの時間は
  ツールと処理の区切りによります（`tournament` は進行中の対局の終了を待ちます）。
- 停止要求は 1 回だけ受け付けます。ファイルが残っていても、2 回目の要求（強制終了）にはなりません。
- 受け付けると、状態ファイルの `state` が `stopping` になります。Ctrl-C で止めたときも同じです。
- 止まった後の終了コードと出力は、Ctrl-C で止めたときと同じです。
- 起動の前からファイルがあると、起動の時点で停止要求として受け付けます。呼び出し側は、起動の前に
  古いファイルを消してください。
- 停止要求ファイルの見張りを始められないときは、止められないまま走らせないよう、エラーで終わります。
