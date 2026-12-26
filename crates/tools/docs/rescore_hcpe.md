# rescore_hcpe — HCPE の評価値を NNUE 探索で付け直す

[38 バイトの HCPE](hcpe-format.md)（cshogi の HuffmanCodedPosAndEval）を固定深さで探索し、`eval` だけを差し替えます。局面、`bestMove16`、`gameResult`、非ゼロの `dummy` を含む残りの 36 バイトはそのままです。

## クイックスタート

```bash
cargo run --release -p tools --bin rescore_hcpe -- \
  --in "$SHOGI_DATA/teachers/pool/chunk_*.hcpe" \
  --out-dir "$SHOGI_DATA/teachers/teacher_d15" \
  --nnue "$SHOGI_DATA/nnue/model.bin" \
  --depth 15 --nodes 0 --hash-mb 32 --threads 0
```

- 入力とは別の出力先を使います。入力のファイル名はディレクトリが違っても重複できず、末尾が `.tmp`・`.meta` の名前も使えません。
- LayerStacks でヘッダーに `ls_bucket=` が無い場合は、下記の振り分けの指定も要ります。
- 中断後は同じコマンドを実行します。完了したファイルを飛ばして、処理中のファイルも途中から再開できます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--in PATH...` | 必須 | 入力 HCPE。複数指定や glob に対応し、決まった順に処理する |
| `--out-dir DIR` | 必須 | 入力と同じファイル名で HCPE を書くディレクトリ |
| `--nnue PATH` | 必須 | NNUE モデル |
| `--fv-scale N` | `0` | FV_SCALE。0 はヘッダーから自動判定、1 以上で指定（none/threat の LayerStacks は 28） |
| `--ls-bucket-mode MODE` | — | `progresskpabs` / `progresskpabsq16` / `kingrank9`。`ls_bucket=` が無い LayerStacks では必須。`kingrank9` はモデルの格納バケット数が 9 の場合のみ選べます |
| `--ls-progress-buckets N` | — | `ls_bucket=` が無い LayerStacks で `progresskpabs` / `progresskpabsq16` を選ぶ場合は必須（1 以上、モデルの格納数以下）。`kingrank9` では指定しない |
| `--ls-progress-coeff PATH` | — | 進行度方式の係数。振り分け数が 1 なら省略可、2 以上なら必須。`kingrank9` では指定しない |
| `--spsa-params PATH` | — | 各局面に適用する探索パラメータ（USI の `SPSAParamsFile` 形式）。省略時はエンジンの既定値。`rshogi-core/fixed-search-params` を付けた[係数を固定したビルド](../../../docs/build.md#探索係数を固定して速くする-fixed-search-params)では、焼き込んだ値と違う係数を警告して無視する |
| `--depth N` | `15` | 探索の深さ。0 で深さを制限しない場合は正の `--nodes` が必要 |
| `--nodes N` | `0` | ノード数の上限。深さだけで制限するときは 0（無制限） |
| `--hash-mb N` | `32` | スレッドごとの置換表（MB）。局面ごとに作り直すので大きくしすぎない |
| `--threads N` | `0` | 処理するスレッド数（0 は利用可能な CPU 数） |
| `--score-clip N` | `32000` | 出力の絶対値の上限（1〜32767） |
| `--skip-in-check` | off | 王手がかかっている局面を出力から除く |
| `--limit N` | `0` | 動作確認などで各ファイルの先頭 N 件だけを処理する（0 は全件） |
| `--overwrite` | off | 完了した出力も処理中の一時ファイルも使わず、最初から処理する |

## LayerStacks の振り分けを指定する

ヘッダーに `ls_bucket=` がある場合は `--ls-*` の 3 項目をすべて省いてください。無い場合は [振り分けの設定条件](nnue-routing.md#起動時の設定条件) に合わせます。たとえば進行度で 8 分割するモデルに SPSA の設定も適用するなら、次を加えます。

```bash
  --fv-scale 28 \
  --ls-bucket-mode progresskpabs --ls-progress-buckets 8 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress.bin" \
  --spsa-params /path/to/search.params
```

## 出力の読み方

`eval` は HCPE の符号規約に従い、手番側の cp を ±`--score-clip` に収めた i16 です。ノード数の上限で反復が途中で止まると、最後に完了した反復の値を使います。

標準エラー出力の `DONE` には処理・再利用・失敗したファイル数と、書いた件数・王手で除いた件数が出ます。レコード数は `processed` のファイルの合計です。途中から再開したファイルは再開前の分も含み、完了済みで飛ばしたファイルは含みません。失敗や中断があると終了コードは非ゼロです。

## 分散処理と再現性

局面ごとに置換表と探索履歴を空にします。入力の順序、分割、スレッド数によらず同じ局面のラベルはビット単位で一致するので、複数のマシンで分けて作ったファイルを連結できます。同時に処理する件数に上限があり、ピークメモリは入力サイズに依存しません。

ラベルの品質を測る `yardstick_label`・`yardstick_score` のうち、`yardstick_label` と共通の `teacher_labeler` で探索します。`yardstick_label` とモデル・FV_SCALE・進行度係数・SPSA・深さ・ノード数・置換表などの条件をそろえると、ラベルがビット単位で一致します。[rescore_psv](rescore_psv.md) は PSV の ONNX・GPU 推論や qsearch-leaf にも使えますが、`--search-depth` ではスレッド内で置換表と履歴を引き継ぎます。

## 中断と再開

起動ごとに各入力を一度全走査し、内容の SHA-256 を照合します。同じサイズの別データや、入力内容の指紋が無い旧形式のメタデータでは再利用しません。

| ファイル | 再開時の扱い |
|---|---|
| 出力と `.meta` | 入力サイズ・内容・設定の指紋が一致し、出力サイズが記録した件数と合う場合だけ飛ばす。出力自体の同じ長さの破損は検出できない |
| `.tmp` と `.tmp.meta` | 入力と設定が一致し、保存した出力件数分のデータがあれば、対応する入力位置から続ける。記録が無い、短い、矛盾する場合は最初から処理する |

前回の保存から入力順に 256 件以上の処理が確定すると、一時出力をディスクに同期してから再開位置を更新します。並列処理の結果がまとめて確定すると、保存間隔は 256 件を超えることがあります。中断を検知したときもエラーが無ければ保存します。電源断後は最後に保存した有効な位置から処理をやり直します。再開しても一度で処理した場合とビット単位で一致します。完了・再開用のメタデータは一時ファイルから名前を変更して確定し、完了後は `.tmp.meta` を消します。

モデル・係数・FV_SCALE・深さ・置換表・上限値・SPSA・`--limit` などの設定を変えたら、別の出力先か `--overwrite` を使ってください。指紋には実行ファイルの変更が反映されません。探索コードを変えた後も、同じ出力先なら `--overwrite` で全件を作り直してください。

## うまくいかないとき

- 出力本体と `.tmp`・`.meta`・各メタの一時ファイルを、全入力・NNUE・進行度係数・SPSA params と起動時に照合します。同じ実体への参照（hardlink を含む）、出力自体の symlink、出力同士の衝突は拒否します。入力と異なる `--out-dir` を指定してください。
- 局面の復号や構築に失敗すると、そのファイルは完成名に変更せず、残りのファイルを処理します。入力を直して再実行してください。
