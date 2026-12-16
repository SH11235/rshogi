# nnue_mcts_gensfen — MCTS の自己対局から HCPE3 教師を生成

CPU でモンテカルロ木探索（MCTS）の自己対局を行い、根で訪問した候補手と訪問数を HCPE3 に記録します。既定では NNUE で葉を評価し、`--onnx` では ONNX モデルから方策と価値を得ます。

## クイックスタート

```bash
cargo build -p tools --no-default-features --features nnue-arch --release \
  --bin nnue_mcts_gensfen --bin hcpe3_to_dl_rows

run_dir="$SHOGI_DATA/runs/rshogi-dl/nnue-mcts-smoke"
mkdir -p "$run_dir"
target/release/nnue_mcts_gensfen \
  --eval-file "$SHOGI_DATA/nnue/<model>/nn.bin" \
  --output "$run_dir/games.hcpe3" --games 16 --workers 4 --visits 512

target/release/hcpe3_to_dl_rows "$run_dir/games.hcpe3" > "$run_dir/games.rows"
```

- モデルのパスを置き換え、出力先の親ディレクトリを作ってください。HCPE3 と診断用の JSONL は別の新しいファイルにします。全局を書き終えてから HCPE3、診断の順に公開し、既存ファイルは上書きしません。
- 例のビルドは NNUE 専用です。ONNX を使うときは既定の機能でビルドし、`--workers 1` にします。

学習用 shard は [HCPE3 からの変換](../../../python/rshogi-dl/README.md#shard-の作成と読み込み)を参照してください。

## オプション

### 対局と出力

| オプション | デフォルト | 説明 |
|---|---|---|
| `--eval-file PATH` | 必須 | NNUE または ONNX モデル |
| `--output PATH` | 必須 | HCPE3 の出力先 |
| `--diagnostics PATH` | — | 着手ごとの診断用 JSONL |
| `--startpos-file PATH` | — | 開始局面の HCP。省略すると平手 |
| `--games N` | `16` | 対局数（1 以上） |
| `--workers N` | `1` | 並列に生成する対局数（1 以上、ONNX では 1） |
| `--seed N` | `1` | 乱数の種（0 以上の整数） |
| `--max-moves N` | `512` | 引き分けにする手数の上限（1〜512） |
| `--sample-plies N` | `24` | 訪問数に応じて着手を抽選する手数（0〜65535） |

### 評価と事前確率

| オプション | デフォルト | 説明 |
|---|---|---|
| `--onnx` | off | ONNX で CPU 推論。`dlshogi-onnx` が必要。`--prior`・`--prior-temperature`・`--fv-scale` と振り分けの 3 項目は併用不可 |
| `--onnx-batch-size N` | `1` | まとめて評価する局面数の上限（1〜1024）。`--onnx` が必要 |
| `--value-scale X` | `600` | 評価値と勝率の換算尺度（正の有限値） |
| `--prior MODE` | `uniform` | NNUE の事前確率。`uniform`・`static`・`qsearch` |
| `--prior-temperature X` | `100` | `static`・`qsearch` の softmax 温度（cp、正の有限値） |
| `--fv-scale N` | `0` | NNUE の FV_SCALE（0 は自動、1 以上で指定） |
| `--ls-bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks で必須。`progresskpabs`・`progresskpabsq16`・`kingrank9`（格納数 9 限定、`--ls-progress-buckets` と `--ls-progress-coeff` はともに指定不可） |
| `--ls-progress-buckets N` | — | `ls_bucket=` のない LayerStacks で進行度方式を使う場合に必須。学習時の振り分け数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度方式の係数（USI の `LS_PROGRESS_COEFF`）。`ls_bucket=` のない LayerStacks で進行度方式を使い、振り分け数が 2 以上なら必須 |

### 探索量と詰み探索

| オプション | デフォルト | 説明 |
|---|---|---|
| `--visits N` | `512` | 1 手のシミュレーション数の上限（2〜65535） |
| `--tree-memory-mb N` | `16` | 並列対局ごとの探索木の上限（MiB、1〜1024） |
| `--cheap-visits N` | — | 浅い手の上限（2〜`--visits`）。`--cheap-probability` が必要 |
| `--cheap-probability P` | — | 浅い手にする確率（0〜1）。`--cheap-visits` が必要 |
| `--reduce-visits-threshold T` | — | 訪問数を減らし始める勝率（0.5 以上 1 未満）。`--reduced-visits` が必要 |
| `--reduced-visits N` | — | 減らしたときの下限（2〜`--visits`）。`--reduce-visits-threshold` が必要 |
| `--reduce-visits-lookback N` | `3` | 判定に使う直近の手数（1〜65535）。`--reduce-visits-threshold` が必要 |
| `--leaf-dfpn-nodes-limit N` | `0` | 葉ごとの df-pn ノード数の上限（0 は無効） |
| `--root-dfpn-nodes-limit N` | `0` | 各手の根の df-pn ノード数の上限（0 は無効） |

### 投了と方策教師

| オプション | デフォルト | 説明 |
|---|---|---|
| `--resign-threshold T` | — | 投了の勝率（0.5 以上 1 未満） |
| `--resign-consecutive N` | `3` | 閾値を超え続ける手数（1〜65535）。`--resign-threshold` が必要 |
| `--resign-min-ply N` | `1` | 投了できる最初の手数（1〜65535）。`--resign-threshold` が必要 |
| `--resign-playthrough P` | `0` | 投了を見送る対局の割合（0〜1）。`--resign-threshold` が必要 |
| `--root-forced-visits-coeff X` | `0` | 強制探索と票の刈り込みの係数（非負の有限値） |
| `--root-prior-boost-permille N` | `0` | 候補を持ち上げる確率（千分率、0〜1000）。正の雑音とは併用不可 |
| `--root-dirichlet-weight W` | `0` | Dirichlet 雑音を混ぜる割合（0〜1）。正なら持ち上げは使えない |
| `--root-dirichlet-total-concentration A` | `10.83` | 雑音の総集中度（0.001〜10000） |

## NNUE の設定

学習時の設定に合わせて `--fv-scale` を指定できます。

LayerStacks のヘッダに `ls_bucket=` があれば振り分けの指定をすべて省きます。無ければ学習時と同じ方式を指定します。進行度方式では 1 bucket のときだけ係数を省けます。両玉の相対段で選ぶ `kingrank9` では進行度の引数を指定するとエラーになります。HalfKP など LayerStacks 以外では振り分けを指定しないでください。設定の不足や競合はエラーになります。

方式ごとの条件と入力エラーの扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

`--value-scale`（既定600）は NNUE スコアを sigmoid で手番側期待得点に変換する試作値です。通常の探索では、根の勝率を同じ尺度で逆変換し、評価値を −10000〜10000 に制限してから四捨五入し、HCPE3 の eval 欄に保存します。`hcpe3_to_dl_rows` は value 教師に対局結果を使います。

`--prior uniform|static|qsearch` で合法手の事前確率を選びます。既定の `uniform` は全合法手を等確率にします。`static` は各合法手の直後の NNUE 静的評価、`qsearch` はそこから最大8手の静止探索の評価を使います。終局する手の確定勝ちと確定負けにはそれぞれ 32000 cp、−32000 cp を使い、非終局の評価はこの範囲の内側に収めます。

`--prior-temperature <cp>`（既定100、正の有限値）は `static` と `qsearch` の softmax 温度です。小さいほど高評価の手に事前確率が集中します。葉の値はどのモードでも `--value-scale` で変換した NNUE 静的評価です。

## ONNX で生成する

採用するモデルに合わせて `ORT_DYLIB_PATH` に ONNX Runtime の共有ライブラリを指定します。

```bash
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
cargo run --release -p tools --bin nnue_mcts_gensfen -- \
  --onnx --eval-file "$SHOGI_DATA/nnue/model.onnx" \
  --output games-onnx.hcpe3 --workers 1 --games 16
```

`--onnx`（既定は無効）を付けると、`--eval-file` に指定した基本 plane または stm-tokens-v1 形式の ONNX モデルを CPU で実行し、方策を合法手の事前確率に、価値を葉の評価に使います。`--onnx-batch-size`（既定 1、範囲 1〜1024）は同じ対局内でまとめて評価する局面数の上限です。`--workers` は 1 を指定し、複数局は順に生成します。`--value-scale` は HCPE3 の評価値への逆変換に使います。

## 開始局面と着手の選び方

`--startpos-file <FILE>` の既定は平手です。指定時は 32 byte の HCP を連結したファイルから、seed と対局番号で各対局の開始局面を一様に復元抽出します。抽選した局面の復号やルール検査に失敗した場合は、ファイル名と局面番号（1 始まり）を表示して終了します。選んだ局面を HCPE3 の開始情報に書き、手数を 1 に戻します。千日手、連続王手、序盤の着手抽選もこの局面から数えます。[select_disagreement_starts](select_disagreement_starts.md) の出力をそのまま指定できます。

`--visits` は1手あたりに完了させる MCTS simulation 数の上限です。最初の simulation は根の展開に使われるため、候補手の総訪問数はこの上限より少なくなります。各 worker の探索木は `--tree-memory-mb`（既定16 MiB）を上限とし、対局中に満杯になればエラーになります。

`--sample-plies`（既定24）までは根の訪問数に比例して着手を選び、その後は MCTS が返した最善手を指します。探索で結果が確定した局面も最善手を指します。対局生成は seed と対局番号で乱数を固定し、出力は対局番号順です。

`--max-moves`（既定512）までに決着しなければ引き分けです。

## 学習に使う手と探索量を調整する

### 浅い手を学習から除く

`--cheap-visits <N>` と `--cheap-probability <P>`（既定は無指定、必ず両方を指定）で、各手を確率 P で「浅い手」にします。浅い手は simulation 数の上限を N（2 以上 `--visits` 以下）に下げて探索し、対局を進めるためだけに使います。`--sample-plies` 以内の浅い手は、浅い探索の訪問数に比例して着手を選びます。HCPE3 には実着手と評価値だけを書き、候補手を 0 個にするので、`hcpe3_to_dl_rows` は浅い手を盤上で進めるだけで学習行にしません。終了時に表示する `positions` は浅い手も数えます。浅い手かどうかは seed と対局番号から決まる、着手の抽選とは別の乱数列で選びます。

### 大差の局面も教師に残す

`--reduce-visits-threshold <T>` と `--reduced-visits <N>`（既定は無指定、必ず両方を指定）で、大差の局面の simulation 数を減らします。`--reduce-visits-lookback`（既定3）はこの閾値とともに指定します。直近の指定手数分の根の勝率がすべて同じ側に T（0.5 以上 1.0 未満）を超えて偏っているとき、その中で最も偏りの小さい勝率 e から `((e − T) / (1 − T))²` を求め、`--visits` から N（2 以上 `--visits` 以下）へその割合だけ近づけます。対局の最初の lookback 手は減らしません。浅い手の勝率も直近の手に数えます。浅い手に選ばれた手は `--cheap-visits` を使います。減らした手の候補手は通常どおり保存するので、訪問数の少ない方策教師が同じ重みで入ります。

訪問数の削減と投了は、どちらも探索後の根の勝率で判定します。NNUE では葉の評価値を `--value-scale` で勝率に変換するため、この尺度に合わせて閾値を決めてください。`--onnx` ではモデルの勝率をそのまま探索に使い、`--value-scale` は HCPE3 の eval を書くときだけ使います。T は 0〜1 の勝率です。−1〜1 の勝敗値で書かれた閾値 t を移すときは `(t + 1) / 2` に換算します（勝敗値 0.9 は勝率 0.95）。

## 投了の判定と監査

`--resign-threshold <T>`（既定は無指定）で投了を有効にします。直近 `--resign-consecutive` 手（既定 3）の探索後の根の勝率が同じ側で T を超え、かつ `--resign-min-ply`（既定 1）手目以降なら、その側の勝ちで終了します。T の範囲は 0.5 以上 1 未満です。判定した局面の着手は記録しません。閾値を指定すると、標準エラーの終了行に実際に投了で打ち切った対局数を `resigned` として表示します。

`--resign-playthrough <P>`（既定 0、範囲 0〜1）は投了を見送る対局の割合です。seed と対局番号で抽選し、該当対局は最後まで指します。投了相当の判定があれば、終了時に標準エラーへ `resign_audit game=… ply=… predicted=… result=…` を 1 行記録します。対局番号と手数は 1 始まり、予測と結果は先手勝ち 1、後手勝ち 2、引き分け 0 です。標準エラーをファイルに保存し、`resign_audit` 行を集計できます。

## 方策教師の票数を調整する

### 強制探索

`--root-forced-visits-coeff <k>`（既定 0、非負の有限値）は、根の子の事前確率と訪問数で決まる強制探索と、探索中の平均評価値を含む PUCT から逆算する教師の票の刈り込みを行います。各訪問の重みは 1 です。根の子の事前確率を P、子の訪問総数を N とすると、一度以上選ばれた子のうち、訪問数が `sqrt(P × N × k)` に満たない子を優先します。バッチ内の予約も 1 訪問として数えます。最多訪問手を基準手としてその票数を残し、他の手は基準手の PUCT に並ぶための訪問数を逆算して切り上げ、実訪問数を上限にします。0 票の手は保存しません。

### 候補の持ち上げ

`--root-prior-boost-permille <N>`（既定 0、範囲 0〜1000）は、根で選択するたびに候補ごとに独立に N/1000 の確率で、その選択に使う事前確率を `(P + 1) / 2` にします。持ち上げで選ばれる手が変わった完了訪問だけを、その手の教師の票から差し引きます。強制探索と併用すると強制訪問を優先し、票数には両方の上限を適用します。持ち上げの乱数は seed と対局番号で決まる専用系列です。控除で全手が 0 票になった場合は実訪問数を使います。序盤の着手抽選は、強制探索が有効なら方策教師と同じ票数を、無効なら実訪問数を使います。

### Dirichlet 雑音

`--root-dirichlet-weight <W>`（既定 0、範囲 0〜1）は、根の展開時に一度だけ、各手の事前確率を `(1 − W) × P + W × 雑音` にします。`--root-dirichlet-total-concentration <A>`（既定 10.83、範囲 0.001〜10000）で総集中度を指定します。A の半分を合法手に均等配分し、残り半分を `ln(min(P, 0.01) + 1e-20)` が合法手の平均を上回る量に比例して配分します。全手同率なら各手の集中度は A / 合法手数です。

雑音は seed と対局番号で決まる専用の乱数列から引き、W = 0 では乱数を消費しません。正の W と候補の持ち上げは併用できません。`--cheap-visits` の対象に選ばれた手では、根の雑音・強制探索・持ち上げをすべて無効にします。診断出力の `prior` は混合後の値です。雑音による訪問は教師の票から差し引かず、強制探索を併用した場合は通常どおり刈り込みます。

## 詰み探索

`--leaf-dfpn-nodes-limit <N>` は MCTS の葉ごと、`--root-dfpn-nodes-limit <N>` は各手の根での df-pn ノード上限です。どちらも既定は 0（無効）です。葉で証明した勝ちは MCTS に伝播します。根の探索は worker ごとに 16 MiB の置換表を使い、時間制限を設けません。局面・対局履歴の作業領域は同じ対局の各手で再利用します。

入玉宣言勝ちは根の詰み探索より優先されます。手数上限を越えた局面や対局履歴で終局した局面も根の詰み探索を省きます。それ以外の局面では、毎手の訪問予算を抽選する前に根の詰みを調べます。手順は対局履歴と手数上限を含む対局ルールで再検証します。証明できなければ通常の探索に進みます。証明できれば、根の雑音・強制探索・着手抽選・投了判定を行わず、序盤も含めて詰みの初手を記録し、手番側の勝ちで終局します。

根・葉とも受け方に複数の合法応手がある詰みを採用します。対局ルールの再検証は df-pn が返した読み筋に限るため、読み筋外の応手が対局ルールによって逃れになる可能性があります。

最終手として詰みの初手を HCPE3 に保存します。評価値は 30000、候補数は 0 で、終局理由の追加ビットはありません。`hcpe3_to_dl_rows` は初手を棋譜として再生し、その局面の学習行を出力しません。診断出力では `static_value` は `null`、`search_value` は 1、`candidates` は空です。

## 診断出力の読み方

終了時に標準エラー出力に出る `games` は対局数、`positions` は浅い手を含む記録した手の数です。

`--diagnostics <FILE>`（既定は無指定）で、HCPE3 に記録した着手ごとに JSON Lines を別ファイルに書きます。`game` と `ply` はともに 1 始まりで、並び順は HCPE3 と同じです。`played` は USI 表記の実着手、`static_value` は根の展開時に評価器が返した値、`search_value` は探索後の根の値です。`candidates` は未訪問を含む全候補で、各要素は USI 表記の `move`、探索前の `prior`、控除前の実訪問数 `visits`、訪問値の算術平均 `mean_value`（未訪問は `null`）を持ちます。`static_value`・`search_value`・`mean_value` は根の手番側の期待得点（0〜1）です。浅い手も探索の統計を出し、投了で指さなかった手は出しません。
