# tournament — 並列トーナメント・SPRT 検定

`tournament` は、USI エンジン同士の対局を並列実行するツールです。棋力比較、SPRT 検定、棋譜の継ぎ指し、候補手の比較に使えます。対局ログは `analyze_selfplay` で集計できる JSONL 形式で保存されます。

この文書では、エンジン 2 つの組み合わせを **対戦カード**、同じ開始局面で先後を入れ替えて指す 2 局を **ペア** と呼びます。

## モード一覧

| モード | 用途 | 主なオプション |
|---|---|---|
| [総当たり](#2-エンジンの棋力を比較する) | すべてのエンジンが互いに対局する | `--engine` を 2 つ以上 |
| [base-vs-N](#エンジンと対局数) | 基準エンジンと他の各エンジンを対局させる | `--base-label` |
| [SPRT](#sprt-で棋力差を検定する) | 2 エンジンの棋力差を逐次検定し、境界到達で自動停止する | `--sprt --sprt-test-label` |
| [単局](#棋譜を引き継いで1局指す) | 先手と後手を固定して 1 局だけ指す | `--single-game` |

## ビルド

リポジトリのルートで、対局ツールと集計ツールをまとめてビルドします。

```bash
cargo build --release -p tools --bin tournament --bin analyze_selfplay
```

Windows では実行ファイルに `.exe` が付きます。

## クイックスタート

### 2 エンジンの棋力を比較する

対局させる USI エンジンを 2 つ用意し、評価関数などの初期設定を済ませてください。以下の `--engine` には、それぞれの実行ファイルのパスを指定します。上のビルドではエンジン本体は作られません。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-v1-vs-v2"

./target/release/tournament \
  --engine /path/to/engine-v1 --engine-label v1 \
  --engine /path/to/engine-v2 --engine-label v2 \
  --startpos-file /path/to/start_sfens.txt \
  --games 100 --byoyomi 1000 --hash-mb 256 --threads 1 --concurrency 8 \
  --seed 42 --out-dir "$RUN"

./target/release/analyze_selfplay "$RUN"
```

実行時の要点は以下のとおりです。

- `--games 100` は各方向 100 局です。先後を入れ替えて計 200 局指します。
- 棋力評価では、1 行 1 局面の開始局面ファイルを用意して `--startpos-file` で指定してください。リポジトリには同梱していません。省略すると全局が平手初期局面になります。
- 秒読み、フィッシャー時計、探索深さ、ノード数のいずれかを指定してください。組み合わせの条件は [時間・探索制限](#時間探索制限) を参照してください。
- 同じバイナリを 2 回以上登録するときは `--engine-label` が必須です。
- `--out-dir` は実行ごとに新しいディレクトリを指定してください。既存の対局出力があると起動を拒否します。
- 既定では 10 局ごとに進捗を表示します。`Ctrl-C` を押すと進行中の対局が終わるのを待って結果を保存しますが、中断した実行は再開できません。開始済みのペアを最後まで指して停止するには、`control.json` の `target_games` を `0` にしてください。

### SPRT で棋力差を検定する

基準エンジン `base` に対する候補エンジン `test` の棋力差を逐次検定します。以下は H0 = 0 nElo、H1 = +5 nElo、名目過誤率 α = β = 0.05 の例です。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-sprt-base-vs-test"

./target/release/tournament \
  --engine /path/to/base-engine --engine-label base \
  --engine /path/to/test-engine --engine-label test \
  --startpos-file /path/to/start_sfens.txt \
  --games 5000 --byoyomi 1000 --hash-mb 256 --threads 1 --concurrency 16 \
  --seed 42 \
  --base-label base \
  --sprt --sprt-test-label test \
  --sprt-nelo0 0 --sprt-nelo1 5 --sprt-alpha 0.05 --sprt-beta 0.05 \
  --out-dir "$RUN"
```

- LLR が境界に達すると `accept_h1` または `accept_h0` で自動停止します。境界に達しない場合は各方向 5,000 局、最大計 10,000 局で終了します。
- `--sprt-base-label` を省略すると `--base-label` を使います。
- 採否の判定は終了サマリの `stopped_at` を確認してください。境界に達しないまま上限局数を終えた場合、`stopped_at` は表示されず、採否は未決になります。詳細は [SPRT の読み方と計算](#sprt-の読み方と計算) を参照してください。

### 棋譜を引き継いで1局指す

途中の手順から 1 局だけ指す例です。開始局面ファイルには `startpos moves 7g7f 3c3d` のように 1 局面だけを書きます。

```bash
printf '%s\n' 'startpos moves 7g7f 3c3d' > continuation.txt

./target/release/tournament \
  --engine /path/to/black-engine --engine-label black \
  --engine /path/to/white-engine --engine-label white \
  --single-game --preserve-start-history \
  --startpos-file continuation.txt --nodes 1000000 --max-moves 512 \
  --out-dir runs/selfplay/continuation
```

- 1 番目のエンジンが先手、2 番目が後手を担当します。後手番の局面から始めても手番の割り当ては変わりません。
- `--preserve-start-history` を付けると、開始局面ファイルの手順を探索と千日手判定の両方に引き継ぎます。`--max-moves` は初手から数えます。
- 開始局面ファイルを省略すると平手初期局面を使います。複数の分岐を比較したい場合は、分岐ごとに開始局面ファイルと出力先を分けて実行します。
- 単局では先後交換、エラー時の再対局、`control.json` による途中変更を行いません。
- `--single-game` はエンジン数 2・開始局面 1 つ・`--concurrency 1` が必要です。`--games`、`--sprt`、`--base-label`、`--startpos-order cycle` とは併用できません。

## CLI オプション

オプションの値にある `IDX` は `--engine` の指定順で、0 から数えます。

`--usi-option`、`--engine-usi-option`、`--engine-params-file`、`--engine-nodes`、`--ponder` は、繰り返し指定することも、複数の値を空白で区切って指定することもできます。

```bash
--ponder 0:true --ponder 1:false
--ponder 0:true 1:false
```

### エンジンと対局数

| オプション | デフォルト | 説明 |
|---|---|---|
| `--engine PATH` | 必須 | エンジンバイナリのパス。2 つ以上指定する |
| `--engine-label LABEL` | パスから自動生成 | エンジンの識別ラベル。`--engine` と同数・同順で指定。自動生成を含め全エンジンで一意が必須。省略時はファイル名で、`rshogi-usi-<名前>` の形なら `<名前>` の先頭 8 文字を使う |
| `--base-label LABEL` | — | base-vs-N モードの基準エンジンラベル。このエンジンを含む対戦カードだけを対局 |
| `--single-game` | off | 指定順に先後を固定して 1 局だけ指す |
| `--games N` | 100 | 対戦カードごと・先後の向きごとの対局数。先後交換で 2×N 局になる |
| `--max-moves N` | 512 | 引き分けとする総手数。SFEN の手数欄と開始手順を含めて数え、開始局面で既に上限以上の場合はエラー |

### 時間・探索制限

| オプション | デフォルト | 説明 |
|---|---|---|
| `--byoyomi MS` | 0 | 秒読みをミリ秒で指定。0 で無効。フィッシャー時計系と排他 |
| `--btime MS` | 0 | 先手の持ち時間をミリ秒で指定。フィッシャー時計用、`--byoyomi` と排他 |
| `--binc MS` | 0 | 先手の 1 手ごとの加算時間をミリ秒で指定。フィッシャー時計用 |
| `--wtime MS` | `--btime` と同値 | 後手の持ち時間をミリ秒で指定。フィッシャー時計専用 |
| `--winc MS` | `--binc` と同値 | 後手の 1 手ごとの加算時間をミリ秒で指定。フィッシャー時計専用 |
| `--depth N` | — | 深さ制限。`go depth N` を送る |
| `--nodes N` | — | 全エンジン共通のノード制限。`go nodes N` を送る。rshogi は全スレッドの合計ノード数で打ち切る |
| `--engine-nodes "IDX:NODES"` | — | エンジン個別の固定ノード数を 1 以上で指定。未指定のエンジンには `--nodes` を適用 |
| `--timeout-margin-ms MS` | 1000 | 時間切れ判定の安全マージンをミリ秒で指定 |
| `--nps-scaling` | off | フィッシャー時計を機械の実測 NPS で補正する |
| `--reference-nps N` | 350000 | `--nps-scaling` の基準 NPS。1 以上、1 スレッドあたり |
| `--min-nps-ratio R` | 0.5 | `--nps-scaling` の足切り倍率。0.0〜1.0 |

時計と `--depth` をどちらも指定しない場合は、すべてのエンジンにノード数が必要です。`--nodes` を指定するか、全エンジンを `--engine-nodes` で指定してください。

### USI オプション

時間計測の条件をそろえるため、未指定のときは `NetworkDelay=0` と `NetworkDelay2=0` を自動で渡します。`MinimumThinkingTime` には、秒読み対局では `--byoyomi` の値を、それ以外では `0` を渡します。フィッシャー (`--btime` / `--binc` / `--wtime` / `--winc`) では `RoundUpToFullSecond=false` も渡します。true のままだと 1 手に 1 秒の下限と秒の切れ目までの延長がかかり、加算が 1 秒未満の時計では持ち時間を早く使い切って、以降は加算だけの実質秒読みになるためです。明示した値が優先されます。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--threads N` | 1 | 各エンジンの `Threads` オプション |
| `--hash-mb N` | 256 | 各エンジンのハッシュ容量を MiB で指定。`USI_Hash` または `Hash` に設定 |
| `--usi-option "Name=Value"` | — | 全エンジン共通の USI オプション |
| `--engine-usi-option "IDX:Name=Value"` | — | エンジン個別の USI オプション。既定では共通オプションにマージし、同名キーを上書き |
| `--strict-engine-usi-option` | off | 個別設定があるエンジンには共通の `--usi-option` を渡さない。`--engine-params-file` も個別設定に含む |
| `--engine-params-file "IDX:FILE"` | — | SPSA `.params` ファイルから対象エンジンの USI オプションを読み込む。`--engine-usi-option` と併用可 |

### 開始局面

| オプション | デフォルト | 説明 |
|---|---|---|
| `--startpos-file FILE` | — | 開始局面ファイル。1 行 1 局面の USI `position` 形式または SFEN。省略時は平手初期局面のみ |
| `--startpos-order MODE` | `random` | 開始局面の割り当て順。`random` / `sequential` / `cycle` から選択 |
| `--seed N` | 自動生成 | `random` 時の開始局面選択 seed。省略時は起動ログに生成値を表示 |
| `--preserve-start-history` | off | 開始局面ファイルの `moves` を探索と千日手判定に引き継ぐ |

### 自動終局の裁定

評価値による裁定はすべて既定 off です。詳細は [ルールによる自動終局](#ルールによる自動終局) を参照してください。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--adjudicate-resign "movecount=3,score=600"` | off | 同じ側の劣勢が続いたら負けとする |
| `--adjudicate-win "movecount=3,score=600"` | off | 同じ側の優勢が続いたら勝ちとする |
| `--adjudicate-draw "movenumber=34,movecount=8,score=20"` | off | 双方の評価が互角のまま続いたら引き分けとする |
| `--adjudicate-agreement "movecount=3,score=800"` | off | 双方が同じ側の優勢を示し続けたら勝敗を決める |

### 並列実行と計算資源

| オプション | デフォルト | 説明 |
|---|---|---|
| `--concurrency N` | 1 | 並列対局数。1 以上 |
| `--max-live-engines-per-worker N` | 2 | ワーカーあたりのエンジン常駐上限。0 で全エンジンを常駐、1 は指定不可 |
| `--ponder "IDX:true\|false"` | 全エンジン false | エンジンごとの ponder 有効化 |
| `--cpu-affinity off\|numa` | `off` | `numa` でワーカーごとに `--threads` 個の論理 CPU を同一 NUMA ノード内で固定。Linux 専用 |

### SPRT

| オプション | デフォルト | 説明 |
|---|---|---|
| `--sprt` | off | SPRT を有効化し、境界到達で自動停止する |
| `--sprt-test-label LABEL` | — | `--sprt` 指定時に必須。検定する側（H1）のエンジンラベル。正の nElo がこの側の優勢を表す |
| `--sprt-base-label LABEL` | `--base-label` | `--sprt` 指定時は本オプションか `--base-label` のどちらかが必須。基準側（H0）のエンジンラベル。検定する側と別の登録済みラベルを指定 |
| `--sprt-nelo0 F` | 0.0 | H0 仮説の nElo。有限値。負値は `--sprt-nelo0 -10` のまま指定可 |
| `--sprt-nelo1 F` | 5.0 | H1 仮説の nElo。有限値、負値可、`nelo0 < nelo1` が必須 |
| `--sprt-alpha F` | 0.05 | 名目第一種過誤率 α。`0 < α < 1` |
| `--sprt-beta F` | 0.05 | 名目第二種過誤率 β。`0 < β < 1` |
| `--sprt-report-interval N` | 10 | 何ペアごとに SPRT の進捗を表示するか。0 は 1 として扱う |

### 出力と進捗

| オプション | デフォルト | 説明 |
|---|---|---|
| `--out-dir DIR` | 必須 | 出力ディレクトリ。既存の対局出力があると拒否する |
| `--report-interval N` | 10 | 何局ごとに進捗を表示するか。0 は 1 として扱う |
| `--job-status-file PATH` | — | 進みと組ごとの勝敗を書く状態ファイル（[状態ファイルの勝敗](#状態ファイルの勝敗)） |
| `--job-stop-file PATH` | — | このファイルが作られたら Ctrl-C と同じ扱いで停止する |

## 対局条件と計算資源の詳細

### フィッシャー時計と先後別の持ち時間

フィッシャー時計では、エンジンへ送る `btime` と `wtime` は加算前の残り時間です。その手に使える時間は「残り時間 + 加算時間」、指した後の残り時間は「残り時間 + 加算時間 − 消費時間」になります。残り時間の下限は 0 です。

先後で異なる時計を指定するときは `--wtime` と `--winc` を使います。

- `--wtime` と `--winc` は独立に省略でき、省略した項目だけ先手と同じ値になります。明示した `0` はそのまま使います。
- `--wtime` や `--winc` だけの指定はできません。先手・後手とも、持ち時間か加算時間のどちらかを正の値にしてください。後手は省略分を補った後の値で判定します。
- `--byoyomi` とは併用できません。`--wtime 0` や `--winc 0` でも併用は拒否されます。
- 時計はエンジンではなく先後に対して割り当てます。先後を入れ替えた 2 局目でも、先手には先手の時計が適用されます。

### 機械の速さによる時計の補正 (`--nps-scaling`)

指定した持ち時間と加算時間を、基準 NPS の機械で使う値として扱います。起動時にこの機械の NPS を測り、次の倍率を持ち時間と加算時間の両方に掛けて対局します。

`補正倍率 = 基準 NPS ÷ 実測 NPS`

ベンチマークと既定値は [`spsa` の `--nps-scaling`](spsa_runbook.md#17-fischer-と-nps-による時計の補正---nps-scaling) と同じなので、SPSA と条件を揃えて SPRT を実行できます。

```bash
./target/release/tournament \
  --engine /path/to/rshogi-usi --engine-label base \
  --engine /path/to/rshogi-usi --engine-label tuned \
  --engine-params-file 1:tuned.params \
  --usi-option EvalFile=/path/to/nn.bin \
  --usi-option RoundUpToFullSecond=false \
  --threads 8 --concurrency 23 --cpu-affinity numa \
  --btime 20000 --binc 2500 --nps-scaling \
  --sprt --sprt-base-label base --sprt-test-label tuned \
  --games 2500 --startpos-file /path/to/start_sfens.txt \
  --out-dir runs/sprt-tuned
```

利用時の制約と挙動は以下のとおりです。

- フィッシャー時計専用です。`--byoyomi`、`--depth`、`--nodes`、`--engine-nodes` とは併用できません。`--reference-nps` と `--min-nps-ratio` は `--nps-scaling` なしでは指定できません。
- 計測対象は SPRT の基準エンジンです。SPRT を使わない場合は `--base-label` が必須です。候補自身の速度低下を持ち時間増加で相殺しないよう、倍率は常に基準エンジン側で決めます。
- 計測対象エンジンの USI オプションに `Threads` を直接指定すると拒否されます。NPS は `--threads` で割って算出するためです。
- 起動時に、`--concurrency` と同じ数のスロットでベンチマーク `spsa-bench-v1` を同時に実行し、倍率を 1 回だけ決めます。各スロットで 4 局面を深さ 12 まで探索してから深さ 16 で計測し、各スロットの `探索ノード数 ÷ 経過秒数 ÷ スレッド数` の全スロット平均を実測 NPS とします。実行中に `control.json` で並列数を変えても測り直しません。
- **計測中は各スロットで全登録エンジンを起動します。** 探索するのは基準エンジンだけですが、`--max-live-engines-per-worker` の上限は対局中に適用されるため、計測時には `登録エンジン数 × 並列数` プロセス分のメモリを見込んでください。
- 実測 NPS が `基準 NPS × --min-nps-ratio` 未満なら起動を中止します。補正後の時計は `round(基準 × 倍率)` とし、0 でない値は最低 1 ms に丸めます。`--timeout-margin-ms` には倍率を掛けません。
- 短い持ち時間では rshogi の秒単位切り上げで補正が効きにくいため、`RoundUpToFullSecond=false` を指定してください。理由は [runbook §17.6](spsa_runbook.md#176-rshogi-の秒単位の時間管理-rounduptofullsecond) にあります。

起動時の標準出力に、実測 NPS と補正後の時計が表示されます。

先後を入れ替えたペアでも、`--engine` で指定したエンジンの登録順は変わりません。
登録順で対局中の NPS に差が出る環境では、各エンジンに共通の倍率を掛ける
`--nps-scaling` ではその差を補正できません。
時間制の結果を読む前に、同じエンジンと評価関数を両方に置き、NPS を登録順ごとに確認してください。
差が出る場合は、候補と基準の登録順を入れ替えた計測も分けて確認し、
一方の登録順だけの NPS や勝率差をエンジン自体の差とみなさないでください。

### 開始局面の割り当て

`--startpos-order` で、各ペアに開始局面を割り当てる順序を選びます。

- **`random`**: `--seed` による決定的な割り当てです。同じ seed、エンジン構成と登録順、開始局面ファイルであれば、同じペア通番に同じ局面が割り当てられます。
- **`sequential`**: 対戦カードごとに、ファイルの先頭から順に開始局面を割り当てます。末尾まで進むと先頭に戻ります（`local_pair_index % 開始局面数`）。`--seed` は使いません。開始局面数が K で `--games` が K の倍数なら、各局面は均等に `2 × games / K` 局ずつ指されます。並列実行時の開始・完了順は保証しません。
- **`cycle`**: 開始局面ファイルを動的に読み直し、対戦カードごとに割り当てペア数が最小の局面を優先して配ります。`--startpos-file` が必須で、`--seed` は使いません。

どの方式でも、先後交換の 2 局とエラー時の再対局には同じ局面を使います。また `random` と `sequential` では、途中で `control.json` から対局数を変えても同じ対戦カード・ペア通番の割り当ては変わりません。

#### 動的な局面集での均一巡回

`--startpos-order cycle` は、新しいペアの 1 局目を配る前に最短 5 秒間隔で開始局面ファイルの更新時刻とサイズを確認します。更新時刻かサイズが変わると SHA-256 で内容の変更を確認し、新しい局面集を正常に読み込めた場合に限り差し替えます。差し替え時には標準エラー出力に次のログを出します。

```text
[startpos] reloaded sha256=... positions=N added=a removed=r
```

- 起動時の読み込み失敗はエラーで終了します。実行中の読み直し失敗は警告を出して直前の局面集を継続します。書き込み途中の読み込みを防ぐため、ファイルの更新は一時ファイルへ書いてからファイル名を変更して置き換えてください。
- 入力行は `position ...`、生の SFEN に加えて、`名前<TAB>position ...` の形式を受け付けます。行全体が局面として読めれば名前なしとして扱い、読めなければ最初の TAB を名前の区切りとします。名前の前後と行頭の空白は除き、2 つ目以降の TAB は局面内の空白として扱います。空行と `#` で始まる行は無視します。
- 名前なしの行には正規化した position 文字列の SHA-256 先頭 12 桁を名前として付けます。このため名前なしで同じ局面を 2 行書くと重複名エラーになります。空の名前と名前の重複はエラーです。局面の合法性と `--max-moves` の検査は起動時と読み直し時の両方で行います。
- 対戦カードごとに各局面名へ割り当てたペア数を記録し、割り当て数が最も少ない局面を選びます。同数ならファイル順です。新しく追加された名前は、現在の局面集に含まれる既知の名前の最小ペア数から始めます。既知の名前がなければ 0 から始めます。一度削除された名前が再登場した場合や、同名の局面を書き換えた場合はペア数を引き継ぎます。
- ペアの 2 局目と再対局は、途中でファイルが変わっても 1 局目と同じ局面を使います。

### エンジンに渡す対局履歴

各探索には `position sfen <基点局面> moves <対局開始後の全指し手>` を送ります。送信する指し手がない場合は `moves` を省略します。現在局面だけでなく着手履歴を渡すため、エンジンは過去の反復や連続王手を探索に利用できます。

- 既定の基点は、開始局面ファイルの `moves` を適用した後の局面です。
- `--preserve-start-history` を指定すると、開始局面ファイルの基点から `moves` をそのまま探索と千日手判定の両方に引き継ぎます。開始手順の中で既に千日手が成立している場合は対局エラーになります。生の SFEN より前の履歴は復元できません。
- パス権を使う対局では、基点の `passrights` を `moves` より前に送り、手順の再生で権利を消費します。
- 履歴は各局・再対局ごとに作り直し、両エンジンに同じ手順を渡します。`resign`、`win`、不正手、時間切れ応答は手順に加えず、合法手だけを正規化して記録します。開始局面ファイルの手順とエンジンの指し手は完全合法手集合で検査します。
- この仕様は共有の対局ループを使う `spsa` にも共通です。

### ルールによる自動終局

千日手は常に判定します。盤面、手番、持駒が同じ局面が 4 回現れると、原則として引き分けになります。パス権を使う対局では、双方のパス権も一致している必要があります。既定では、開始手順を適用した後の局面を 1 回目として数えます。`--preserve-start-history` を指定すると、開始手順の途中に現れた局面も数えます。1 回目から連続して王手をかけていた側があれば、その側の反則負けになります。

評価値による裁定はすべて既定 off です。例に挙げた 600 cp や 20 cp はチェスで使われる値で、将棋向けに確かめたものではありません。有効化する前に保存済み棋譜で誤裁定率を確認してください。一致裁定の閾値は [`analyze_selfplay --adjudication-sweep`](analyze_selfplay.md#評価値の一致による裁定の後付け集計) で調べられます。

各裁定の条件は以下のとおりです。評価値はすべて着手側の自己視点です。

- **投了裁定** `--adjudicate-resign`: 評価値が `-score` cp 以下または負の mate となる着手が、同一側で `movecount` 回連続するとその側の負けになります。相手の着手はカウントに含めません。
- **勝ち裁定** `--adjudicate-win`: 評価値が `+score` cp 以上または正の mate となる着手が、同一側で `movecount` 回連続するとその側の勝ちになります。両側を独立に数えます。投了裁定と併用できます。
- **一致裁定** `--adjudicate-agreement`: 両エンジンが同じ側の優勢を示し続けた場合に勝敗を決めます。次の条件が、それぞれの直近 `movecount` 手で続く必要があります。
  - 優勢側のエンジンが `+score` cp 以上、または詰ませる評価を返す。
  - 劣勢側のエンジンが `-score` cp 以下、または詰まされる評価を返す。

  対局全体ではおよそ `2 × movecount` 手に相当します。手数のない `score mate +` / `score mate -` も符号どおりに数えます。片側だけの評価では裁定しません。
- **引き分け裁定** `--adjudicate-draw`: 両側を通じて評価値の絶対値が `score` cp 以下で `movecount` 手連続し、対局開始局面からの手数が `movenumber` 手以上に達したら引き分けになります。`movenumber` と `movecount` は将棋の手数（ply）です。連続回数は `movenumber` 手未満の時点から数えます。

裁定の共通規則は以下のとおりです。

- 次の場合は連続回数を 0 に戻します。条件を満たさない cp、逆向きの mate、評価値がない着手、`lowerbound` / `upperbound` 付きの評価です。勝ち裁定では `mate 0`、引き分け裁定ではすべての mate 評価も 0 に戻します。
- 各フラグのキーはすべて必須で、区切りには `,` または空白を使えます。空白区切りを使うときは値全体を引用符で囲んでください。未知キー・重複キーはエラーです。`movecount` は 1 以上、`movenumber` は 0 以上（`u32`）です。`score` は一致裁定のみ 1 以上、それ以外は 0 以上（`i32`）です。
- 合法手の適用後、`千日手 → 投了裁定 → 勝ち裁定 → 一致裁定 → 引き分け裁定` の順で判定し、終局手も move 行に記録します。
- 千日手・引き分け裁定・最大手数到達は通常の引き分けとして、連続王手の千日手と投了・勝ち・一致裁定は勝敗付きの結果として WLD / pentanomial に算入します。
- `spsa --dispatch async` でも同じ `--adjudicate-agreement` オプションを使えます。

終局理由の一覧は [result 行と終局理由](#result-行と終局理由) を参照してください。

### 相手手番の思考（ponder）

`--ponder IDX:true` でエンジンごとに ponder を有効にします。既定は全エンジン無効です。片側だけ有効にする例は以下のとおりです。

```bash
./target/release/tournament \
  --engine /path/to/engine-a --engine-label a \
  --engine /path/to/engine-b --engine-label b \
  --ponder 0:true 1:false --games 10 --byoyomi 1000 \
  --out-dir runs/selfplay/ponder-comparison
```

動作の要点は以下のとおりです。

- **送信手順**: `bestmove ... ponder ...` の合法な予想手を末尾に足した `position` と `go ponder` を送ります。予想手がない場合や、最大手数までに次の自手番が来ない場合は開始しません。予想が的中すれば `ponderhit` を送り、外れれば `stop` で bestmove を回収してから実際の手順で通常探索をやり直します。
- **`USI_Ponder` の設定**: 有効にしたエンジンが `USI_Ponder` か `Ponder` を持っていれば `true` を送ります。同じエンジンに `--ponder` と USI オプションの `USI_Ponder` / `Ponder` を両方明示した場合、値は大文字小文字を区別せずに比較し、矛盾があれば起動時にエラーになります。
- **`Stochastic_Ponder`**: `Stochastic_Ponder` を使うには、対象エンジンに `Stochastic_Ponder=true` を渡し、`--ponder IDX:true` も指定してください。送信手順は通常と同じで、rshogi 側が内部で 1 手戻した相手手番の局面から ponder し、`ponderhit` で通常探索へ切り替えます。
- **時間計測**: ponder を有効にしたエンジンの消費時間は、相手の `bestmove` を受信した時点から測ります。予想が外れた場合の `stop` 回収と読み直しの時間は消費に含み、相手手番中の ponder 時間は含めません。ponder が無効なエンジンは `go` 送信後から測ります。
- **評価値と PV の採用**: 予想が的中した場合は、最後に評価値とともに報告された主 PV と、現在保持している PV の先頭手をそれぞれ `bestmove` と照合します。どちらかが欠けている場合や一致しない場合、または `resign` / `win` / 時間切れの場合は、評価値と PV を記録せず裁定にも使いません。`nodes`・`nps`・`time` は保持します。`last_exact_primary` は別に照合し、その先頭手が `bestmove` と一致する場合だけ残します。なお、駒打ちなどで先読みの PV 先頭手と `bestmove` が文字列だけ一致する場合は区別できません。
- **USI 規約違反への対処**: `ponderhit` より前に `bestmove` を返すエンジンでも、的中時は同様に PV を検査してその手を採用し、不一致時は `stop` の回収で読み捨てて次の探索や対局に持ち越しません。
- **終局時の回収**: 終局時に残っている ponder は `stop` で回収します。5 秒以内に回収できない場合は確定した対局結果を保持したままワーカーを退役させ、次の対局に新しいプロセスを使います。時間切れ後に回収へ失敗しても時間切れ負けのまま記録します。

#### CPU の割り当てと時計補正

ponder 中は 1 局の 2 エンジンが同時に CPU を使うため、同時探索スレッド数の上限は `2 × --threads × --concurrency` になります。

- `--cpu-affinity numa` はワーカーごとに `--threads` 個の論理 CPU を確保し、そのワーカー内の全エンジンで共有します。ponder 使用時は CPU 競合が起き得るため、エンジンごとに専用 CPU を分けたい場合は `--cpu-affinity off` にし、ラッパースクリプト等で割り当ててください。
- `--nps-scaling` の事前計測はワーカーあたり 1 エンジンの通常探索で行うため、ponder による CPU 競合を再現しません。ponder の有無が異なる比較では、補正後の時計で計算資源が均等になるとは限りません。

### エンジンの常駐数とメモリ

`--max-live-engines-per-worker`（既定 2）で、各ワーカーが同時に常駐させるエンジンプロセス数の上限を制御します。

- 登録エンジン数が上限以下、または上限に `0` を指定した場合は、全エンジンをワーカー起動時に立ち上げて対局間で再利用します。
- 登録エンジン数が上限を超える場合は、対局開始前に全エンジンを 1 プロセスずつ起動して `isready` と `quit` 後の終了状態を事前確認します。初期化または終了に失敗すると対局を始めずに終了します。
- 対局中は必要なエンジンだけを起動し、空きが足りない場合は最後に使った時点が古いエンジンから終了させて入れ替えます。既定の 2 なら、ワーカーごとの NNUE やハッシュのメモリ消費は最大 2 プロセス分に抑えられます。常駐上限を増やすと、メモリ消費と引き換えに以前使ったエンジンを再利用しやすくなります。
- 入れ替えは通常、ワーカーが次の対戦カードへ移るときに起きますが、再対局の割り込みや `target_games` の増加でも追加で起きることがあります。
- 登録エンジン数が常駐上限を超え、並列数が `2 × --games` 以上の場合は、起動時に警告を表示します。各対戦カードの対局が多数のワーカーに分散し、エンジンの入れ替えが頻繁に起こる可能性があるためです。
- 入れ替えが発生するたびにワーカー番号・終了エンジン・起動エンジンを標準エラー出力へ記録し、終了サマリの `Engine swaps` に合計を表示します。`> tournament.log 2>&1` で標準出力と標準エラーをまとめて保存すると確認しやすくなります。

## 用途別レシピ

### 同じバイナリで異なる評価関数を比較する

同じ実行ファイルを 2 回登録し、`--engine-label` で区別して `--engine-usi-option` で別々の評価関数を渡します。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-nnue-compare"

./target/release/tournament \
  --engine target/release/rshogi-usi --engine-label new-net \
  --engine target/release/rshogi-usi --engine-label base-net \
  --engine-usi-option "0:EvalFile=$SHOGI_DATA/nnue/new.bin" \
  --engine-usi-option "1:EvalFile=$SHOGI_DATA/nnue/base.bin" \
  --startpos-file /path/to/start_sfens.txt \
  --games 100 --byoyomi 1000 --threads 1 --hash-mb 256 --concurrency 8 \
  --seed 42 --out-dir "$RUN"
```

### 外部エンジンとの対局

rshogi と YaneuraOu のように USI オプション体系が異なるエンジン同士で対局するときは、`--engine-usi-option` で個別に設定します。共通 `--usi-option` を渡したくない場合は `--strict-engine-usi-option` を併用します。

```bash
./target/release/tournament \
  --engine target/release/rshogi-usi --engine-label rshogi \
  --engine /path/to/YaneuraOu-binary --engine-label yaneuraou \
  --strict-engine-usi-option \
  --engine-usi-option "0:EvalFile=eval/model.bin" \
  --engine-usi-option "1:EvalDir=/path/to/eval_dir" \
  --engine-usi-option "1:FV_SCALE=28" \
  --engine-usi-option "1:BookFile=no_book" \
  --startpos-file /path/to/start_sfens.txt \
  --games 100 --byoyomi 1000 --concurrency 8 --seed 42 \
  --out-dir runs/selfplay/$(date +%Y%m%d_%H%M%S)-rshogi-vs-yo
```

### 先後で異なる持ち時間にする

先手 3 分 + 2 秒加算、後手 10 分 + 2 秒加算の例です。

```bash
./target/release/tournament \
  --engine /path/to/engine-a --engine /path/to/engine-b \
  --startpos-file /path/to/start_sfens.txt \
  --games 10 --out-dir runs/asymmetric-clock \
  --btime 180000 --binc 2000 --wtime 600000 --winc 2000
```

### 同じエンジン同士で候補手を比べる

候補手を指した後の局面を開始局面ファイルに 1 行ずつ書きます。

```text
position startpos moves 7g7f
position startpos moves 2g2f
```

同じエンジンを別ラベルで 2 つ登録し、`--startpos-order sequential` で各局面へ均等に対局を配ります。結果は `analyze_selfplay --by-startpos` で開始局面別の先手・後手成績として比較します。

```bash
./target/release/tournament \
  --engine /path/to/rshogi-usi --engine-label a \
  --engine /path/to/rshogi-usi --engine-label b \
  --usi-option "EvalFile=$SHOGI_DATA/nnue/model.nnue" \
  --startpos-file /path/to/candidates.txt --startpos-order sequential \
  --games 20 --btime 300000 --binc 10000 \
  --out-dir runs/candidates

./target/release/analyze_selfplay --by-startpos runs/candidates
```

- 候補 2 つで `--games 20` とすると、各候補が 10 ペア・計 20 局ずつ指されます。
- 先手勝ち・後手勝ちは盤上の手番で集計します。平手から偶数手の開始局面では、最後の候補手を指した側が後手になります。
- 対局を短縮したい場合は、誤裁定率を事前に確認したうえで `--adjudicate-resign` や `--adjudicate-win` を追加できます。集計の詳細は [analyze_selfplay](analyze_selfplay.md#開始局面別の集計) を参照してください。

## SPRT の読み方と計算

### SPRT 出力例

```text
[SPRT pair=1014 | test vs base] LLR=+2.950 (bounds -2.94..+2.94)  nelo=+38.05 ± 15.12  penta=[184, 15, 508, 17, 290]  state=accept_h1 (stopped at pair=1014)
[SPRT] terminal decision reached; draining 15 in-flight game(s) and closing started pairs...

=== SPRT Summary (test vs base) ===
bounds: LLR ∈ [-2.944, +2.944]  (alpha=0.05, beta=0.05)
nelo hypotheses: H0=+0.0  H1=+5.0
stopped_at:  pairs=1014, LLR=+2.950, decision=accept_h1
             nelo=+38.05 ± 15.12  penta=[184, 15, 508, 17, 290]
final:       pairs=1022, LLR=+2.889, decision=running
             nelo=+37.02 ± 15.06  penta=[187, 15, 512, 17, 291]
================================
```

- `stopped_at` は、LLR が初めて境界に達した時点の集計です。採否はこの時点で確定します。停止後の進捗行の `state=` も、停止時の判定とペア数を示します。
- 境界到達後は新しいペアの 1 局目を発行しません。1 局目を始めていたペアの 2 局目と、エラーになったペアの再対局だけを指し終えて終了します。このため、正常に終わった実行に片側だけのペアは残りません。
- `final` は、停止時に進行中だった対局の結果を加えた最終集計です。`final` の `decision` が `running` になる場合がありますが、採否には `stopped_at` の判定を使ってください。`stopped_at` は `meta.json` の `sprt_stopped_at` にも保存されます。

### SPRT 用語

| 用語 | 意味 |
|---|---|
| **LLR** | 対数尤度比。H1 と H0 のどちらがデータをよく説明するかを示す値 |
| **nElo** | pentanomial ペアスコアの分散で正規化した Elo。引き分け率に依存しにくい棋力差の推定値 |
| **penta** | ペア 2 局の結果を `[LL, LD, DD/WL, WD, WW]` の 5 区分に数えた分布。中央の `DD/WL` は両局引き分けと 1 勝 1 敗をまとめた区分 |
| **accept_h1** | LLR が上側境界に達し、H1 を採択 |
| **accept_h0** | LLR が下側境界に達し、H0 を採択 |

### LLR の計算と保存ログの再計算

LLR は pentanomial の 5 区分件数から計算します。ゼロの区分にだけ `0.001` 件を補い、補正後の合計で確率を正規化します。LLR の乗数も事前件数を含む合計を使います。表示用のペア数・WLD・nElo は観測件数のままで、pentanomial の仮説変換には `sqrt(2)` を使います。

この算術処理は [fishtest の件数補正](https://github.com/official-stockfish/fishtest/blob/93fe81eb8256b870ab759ec4470f6251fe985827/server/fishtest/stats/LLRcalc.py#L216-L231) に合わせています。ただし、MLE / ITP ソルバーの収束条件は同一ではなく、連続監視時の誤判定率を較正したものでもありません。H1 を採択しても、実際の棋力差が H1 の設定値以上だと保証されるわけではありません。H0 を採択した場合も同様です。

保存済みログの LLR は `analyze_selfplay --sprt` で再計算できます。ただし、最終集計だけからは最初の境界通過時点を再現できません。

## 運用（途中変更・エラー・中断）

### 実行中に局数・並列数を変える（control.json）

実行中の出力ディレクトリに `<out-dir>/control.json` を置くと、再起動せずに目標局数と並列数を変更できます。`tournament` は 500 ms 間隔でこのファイルを監視し、前回値から変わった項目だけを対局の区切りで適用します。

```json
{
  "target_games": 300,
  "concurrency": 16
}
```

- 変更したい項目だけを書けます。`target_games` は `--games` と同じ、対戦カードごと・各方向の局数です。
- 目標局数を減らすと、各対戦カードで新しい目標に達するまで対局を続けます。すでに目標に達した対戦カードでは、新しいペアを開始しません。
- 途中で停止するには `target_games` を `0` にします。進行中の対局、開始済みペアの 2 局目、必要な再対局を終えてから正常終了します。
- 目標局数を増やした場合も、開始済みペアのもう 1 局を完了させてから次の対戦カードへ移るため、`pair_index` と先後スロットの対応が保たれます。
- `concurrency` の `0` と、`--cpu-affinity numa` 使用時に起動時の `--concurrency` を超える値は、警告を出して無視します。
- ファイルを読み込めない場合は警告を出さず、現在の設定を維持します。JSON として解釈できない場合は警告を出して無視し、対局を継続します。適用された変更は `<out-dir>/control_history.jsonl` に記録されます。
- `--single-game` では無効です。

### 対局エラーと再対局

ペアのどちらか 1 局で通信エラーやワーカーの panic などの対局エラーが起きた場合、エラーが起きた対局と、同じペアのもう 1 局を集計から除外します。同じ `pair_index`・開始局面・先後割り当てのまま最大 2 回まで再対局します。再対局は目標局数に含めません。JSONL の `result` 行には、初回を `0`、再対局を `1`、`2` として `attempt` を記録します。

- 通信エラー、`usinewgame` エラー、ワーカー panic が起きたワーカーは退役させ、そのプロセスは再利用しません。
- 対局中、`new_game`、対局後の ponder 回収中にエンジンが `info string Error:` を出力した場合も対局エラーとして扱い、同じプロセスを再利用しません。起動・初期化時の `info string Error:` は実行全体を停止します。
- エラー通知を伴わない `bestmove resign` は通常の投了です。`info string Warning:` や文中の単なる `error` という語はエラー通知とみなしません。
- 2 回の再対局後もエラーが残ったペアがあると、`meta.json` の `exhausted_pairs` が正になり、実行全体が `invalid: true` になります。エンジンや実行環境の障害とみなし、SPRT の採否は表示せず、終了コードは非ゼロになります。

### 中断時の結果保存と終了状態

`Ctrl-C` を押すと新規対局の発行を止め、実行中の対局が終わるのを待ってから回収できた結果と棋譜を保存して終了します。途中ペアの 2 局目や再対局は始めません。エンジン初期化に失敗した場合も、他ワーカーから回収済みの結果は保存します。

ワーカーはエンジン入れ替え時と終了時に `quit` を送り、終了状態を確認します。終了待ちは `quit` 送信後 3 秒で、標準入力への書き込み時間は含みません。ここで非ゼロ終了・シグナル終了・通信失敗・期限超過による強制終了を検出した場合は、保存済み結果を残したうえで実行を `worker_failed` にし、非ゼロで終了します。対局エラーや ponder 回収期限超過によるワーカー退役は `worker_failed` にせず、対局エラー・再対局として扱います。ただし、終局時に ponder を回収できずに結果を保存して退役するとき、回収できなかったエンジンが強制終了の処理より前に非ゼロまたはシグナルで終了したと確認できた場合は、保存済みの結果を残して実行を `worker_failed`（`invalid=true`）にします。利用者が中断したときはこの判定をしません。Windows では Ctrl-C が同じコンソールの子プロセスに先に届くことがあるため、この退役では `STATUS_CONTROL_C_EXIT`（`0xC000013A`）だけでは失敗とみなしません。

`meta.json` の `run_status` と有効性の関係は以下のとおりです。

| `run_status` | 状態 | `invalid` | 終了コード |
|---|---|---|---|
| `running` | 実行中 | `false`（終了時に確定） | — |
| `completed` | 全対局が有効に完了 | `false` | 0 |
| `completed` | 完走したが、`exhausted_pairs`・`incomplete_pairs`・`unreturned_games` が正、または単局で有効結果が揃わなかった | `true` | 非ゼロ |
| `interrupted` | `Ctrl-C` 等による中断 | `true` | 非ゼロ |
| `worker_failed` | ワーカーの終了検証失敗など | `true` | 非ゼロ |

`incomplete_pairs` は発行済み通常ペアのうち有効な 2 局が揃っていない数、`unreturned_games` は送信済みチケットのうち結果を回収できなかった数を表します。`invalid: true` の実行では最終の SPRT 採否を表示しません。

### 出力先と再実行の規則

出力先は実行ごとに分けてください。中断した対局の再開や、既存の対局結果の上書きには対応していません。

- 出力先ディレクトリ自体が symlink の場合は拒否します。空のディレクトリや、起動前に準備したラッパースクリプトなどは許容します。
- ディレクトリ直下に `meta.json`、`control.json`、`control_history.jsonl`、または `.jsonl` ファイルがあると開始前に拒否します。ただし通常ファイルの `engine_init.jsonl` だけは例外で、対局出力が作られる前に初期化で失敗した同じ `--out-dir` での再実行を許可します。
- 実行中は `.tournament.lock` で OS ファイルロックを保持し、同時起動を防ぎます。このロックファイルは終了後も残りますが、ロック自体は解放されます。

### GUI やスクリプトから呼ぶ

`--describe-json`・`--validate-only`・`--job-status-file`・`--job-stop-file` の使い方は [ほかのプログラムからツールを呼ぶ](job-interface.md) を参照してください。`--job-stop-file` による停止は Ctrl-C と同じ扱いです。

## 結果の集計（analyze_selfplay）

対局結果の JSONL は `analyze_selfplay` で集計します。

```bash
./target/release/analyze_selfplay runs/selfplay/{DIR}
```

- エンジン別勝敗、直接対決の Elo / nElo 差、平均手数、NPS、深さ、エラー関連件数などを表示します。
- 直接対決は通常、エンジンラベルの辞書順で左側の視点で表示します。`--sprt` 指定時は検定対象ペアを `test vs base` の順にし、Elo / nElo の符号も `test` 視点に揃えます。詳細は [analyze_selfplay の表示の視点](analyze_selfplay.md#表示の視点) を参照してください。
- 保存済みログに対して仮説を指定し、LLR と判定を再計算することもできます。

```bash
./target/release/analyze_selfplay \
  runs/selfplay/{DIR}/*.jsonl \
  --sprt --sprt-base-label base --sprt-test-label test \
  --sprt-nelo0 0 --sprt-nelo1 5
```

有効な 1 回分の実行を、実行時と同じラベル・検定条件で集計すると、`meta.json` に保存された最初の境界到達時点を表示します。複数の実行を合算した場合や、検定条件を変更した場合は表示しません。異なる仮説を指定した事後集計では最終集計から LLR を再計算するため、別の仮説で何局目に停止したかは求められません。集計や KIF 変換の詳細は [analyze_selfplay](analyze_selfplay.md) と [jsonl_to_kif](jsonl_to_kif.md) を参照してください。

## 付録: 出力ファイルと JSONL 仕様

### ファイル一覧とカードのファイル名

| ファイル | 内容 |
|---|---|
| `pair-{i}-{j}__{label_i}-vs-{label_j}.jsonl` | 対戦カードごとの対局ログ。先後交換の両方向を含む |
| `meta.json` | 実行設定、エンジン一覧、終了状態、エラー集計、SPRT 停止時点 |
| `engine_init.jsonl` | 各エンジンプロセスの起動・初期化ログ |
| `control.json` | 実行中の動的制御ファイル。利用者が配置する |
| `control_history.jsonl` | `control.json` による変更履歴 |
| `.tournament.lock` | 同時起動防止用のロックファイル |

カードファイル名の `i` と `j` は `--engine` を指定した順の番号で、0 から数えます。常に `i < j` です。表示用のラベル部分は各ラベルの先頭 48 文字を取り、ASCII 英数字・`_`・`-` 以外を `-` に置換して前後の `-` を除きます。空になった場合は `engine` を使います。`meta.json` や集計出力のラベルには元の文字列をそのまま使います。

### meta.json

`settings` には以下の項目を記録します。

| 項目 | 記録内容 |
|---|---|
| `games` | 通常は各対戦カードの合計局数 `2 × --games`。単局は `1` |
| `single_game` | 単局の場合に `true` |
| `preserve_start_history` | 開始手順を引き継ぐ場合に `true` |
| `startpos_order`, `seed` | 開始局面の割り当て方式と乱数 seed |
| `max_moves` | 最大手数 |
| `adjudicate_*` | 有効な裁定設定のみ |
| `byoyomi` | 秒読み時間 |
| `btime`, `binc` | 補正後の先手の持ち時間と加算時間。0 の項目は省略 |
| `wtime`, `winc` | 補正・補完後の後手の持ち時間と加算時間。0 も記録 |
| `timeout_margin_ms` | 時間切れ判定の余裕 |
| `threads`, `hash_mb` | スレッド数とハッシュ容量 |
| `depth`, `nodes` | 共通の探索制限を指定した場合に記録 |

このほかトップレベルに `engines`（index・ラベル・パス・USI オプション・ノード予算・`ponder` 有効フラグ）、`start_positions`（起動時の開始局面一覧、`cycle` 時も起動時のまま）、終了状態・エラー集計（`run_status`、`error_pairs`、`retried_pairs`、`exhausted_pairs`、`incomplete_pairs`、`unreturned_games`、`invalid`）、`sprt_stopped_at`、`nps_scaling`、`ponder` を記録します。

### engine_init.jsonl

各エンジンプロセスについて、最初の `readyok` または初期化失敗までに受け取った `info string` 行を記録します。

| フィールド | 内容 |
|---|---|
| `type` | 固定値 `engine_init` |
| `phase` | `bench` は NPS 計測、`preflight` は事前確認、`match` は対局 |
| `slot_index` / `worker_id` | 計測スロットまたはワーカー番号。1 始まり |
| `ready` | ponder の設定と追加の `isready` まで成功すると `true` |
| `pid` | プロセス ID。起動自体に失敗した場合は `null` |
| `error` | 失敗時のエラー先頭行。成功時は `null` |

このほか起動時刻、エンジン index、集計用の `label` も記録します。再実行時に初期化ログを開けない場合や書き込みに失敗した場合は、標準エラー出力に警告を出して対局処理を継続します。

### result 行と終局理由

単局では `pair_index` と `pair_slot` を付与しません。`--startpos-order cycle` の result 行には `startpos` と `startpos_name` を記録します。`cycle` 時は局面集の差し替えで `startpos_idx` が別局面を指し得るため、局面の特定には `startpos` / `startpos_name` を使ってください。

| `reason` | 意味 |
|---|---|
| `resign` | エンジンの投了 |
| `win` | エンジンの勝ち宣言 |
| `sennichite` | 千日手による引き分け |
| `sennichite_perpetual_check` | 連続王手をかけた側の反則負け |
| `adjudication_resign` | 評価値による投了裁定 |
| `adjudication_win` | 評価値による勝ち裁定 |
| `adjudication_draw` | 評価値による引き分け裁定 |
| `adjudication_agreement` | 両側の評価一致による勝敗裁定 |
| `max_moves` | 最大手数到達による引き分け |
| `timeout` | 時間切れ負け |
| `illegal_move` | 不正な指し手による負け |
| `no_bestmove` | `bestmove` 欠落による負け |
| `error: ...` | ワーカー・エンジン等のエラー。再対局対象 |

### move 行の評価値

move 行の `sfen_before` は着手直前の現在局面です。`eval.depth`、`score_cp`、`pv` などは、届いた `info` 行に存在するフィールドだけを逐次更新した進捗値です。たとえば depth 8 / score 30 / PV の後に `info depth 9 nodes 200` だけが届くと、depth は 9 に更新され、score と PV は前の値が残ります。

`lowerbound` / `upperbound` 付きの不確定評価は `eval.score_bound` に記録します。確定評価では省略します。

USI バックエンドはこれとは別に、同一の `info` 行に揃った主 PV 報告を `eval.last_exact_primary` として保存します。

```json
{"depth":8,"score":{"cp":30},"pv":["7g7f","3c3d"],"raw_line":"info depth 8 score cp 30 pv 7g7f 3c3d"}
```

- **採用条件**: 同じ 1 行に有効な `depth`・`score`・非空の `pv` があり、`multipv` が省略または 1 で、`lowerbound` / `upperbound` がないこと。トークン重複や不正な PV 字句は採用せず、部分行を結合して合成することもありません。不完全な `info` 行や第 2 候補以降の PV が届いても、採用済みの主 PV を維持します。
- **`score` と `raw_line`**: `score` は `{"cp": 整数}`、`{"mate": 符号付き手数}`、`"mate_win"`、`"mate_loss"` の 4 種です。最後の 2 つは `score mate +` / `score mate -` に対応し、不明な詰み手数や評価値を推定して補いません。`raw_line` は採用した `info` 行の原文です。
- **注意点**: この記録は、`lowerbound` / `upperbound` のない主 PV の報告のうち最後のものです。反復の完了、指定深さへの到達、最終 `bestmove` との一致は保証しません。PV の指し手の書式は検査しますが、盤面上の合法性はパーサーでは検査しません。進捗値として記録した `nodes` と `time` をこの `depth` に対応する値として扱わないでください。
- **省略と Native バックエンド**: 該当行がなければ `last_exact_primary` 自体を省略します。Native バックエンドは USI 原文を持たないためこのフィールドを出力しません。Native バックエンドで反復が途中停止し、完了した反復と別の手が先頭に残った場合は、その手の下界・上界の評価値が `score_bound` 付きで記録されます。

### ponder の統計と NPS 補正の記録

ponder を有効にすると、`result` 行の `ponder` に先手、後手の順で統計を記録します。

| 項目 | 意味 |
|---|---|
| `sent` | `go ponder` を送った回数 |
| `hits` | `ponderhit` を送った回数 |
| `hit_rate` | `hits / sent`。未送信なら `null` |

終局時に中断した ponder も `sent` に含めます。最大手数の制限で開始しなかったものは含めません。`meta.json` のトップレベル `ponder` には、エンジンの登録順に合計を記録し、完了時の標準出力にも割合を表示します。正常に回収した再対局分は含みますが、通信エラーで終わった対局の途中統計は含めません。

`--nps-scaling` を指定した場合は、`meta.json` と各 JSONL の meta 行に `nps_scaling` を記録します。

| 区分 | フィールド |
|---|---|
| 計測条件 | `bench_version`, `bench_engine_label`, `bench_depth`, `warmup_depth`, `bench_positions`, `threads`, `slots`, `reference_nps`, `min_nps_ratio`, `measured_at` |
| 実測値と倍率 | `measured_nps`, `slot_nps`, `scale` |
| 補正前の時計 | `reference_btime`, `reference_binc`, `reference_wtime`, `reference_winc` |
| 補正後の時計 | `btime`, `binc`, `wtime`, `winc` |

### 状態ファイルの勝敗

`--job-status-file` を指定すると、状態ファイルの `metrics` に対局者の組ごとの勝敗を載せます。

| 鍵 | 意味 |
|---|---|
| `pair.<i>-<j>.wins` | i が勝った対局数 |
| `pair.<i>-<j>.losses` | i が負けた（j が勝った）対局数 |
| `pair.<i>-<j>.draws` | 引き分けの対局数 |
| `pair.<i>-<j>.games` | 有効な対局数（上の 3 つの和） |

- i・j は `--engine` の指定順に 0 から数えた番号で、i < j です。カードのファイル名の `pair-{i}-{j}` と同じ組を指します。ラベルは載らないので、番号とラベルの対応は引数か meta.json で確認してください。
- 数え方は標準出力の `--- Progress ---` の行と同じです。先後を入れ替えた 2 局がそろった組だけを数え、どちらかが無効（エラー）になった 2 局は数えません。まだ 2 局がそろっていない組も 0 で載せます。
- 組が 64 を超える実行（12 エンジン以上の総当たりなど）では、状態ファイルを小さく保つためこれらの鍵を載せません。
- `--single-game` では載せません。
- 状態ファイルの定期の更新（1 秒に 1 回まで）と同時に更新します。
