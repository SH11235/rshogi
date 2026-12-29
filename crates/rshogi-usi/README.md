**日本語** | [English](README.en.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-usi

USI (Universal Shogi Interface) protocol implementation for the rshogi engine.

## Features

- **Full USI protocol support** - Compatible with GUI applications like ShogiGUI, Shogidokoro, etc.
- **NNUE evaluation** - High-quality position evaluation using neural networks
- **Configurable options** - Thread count, hash size, time management parameters
- **Cross-platform** - Works on Windows, macOS, and Linux

## Installation

```bash
cargo install rshogi-usi
```

Or build from source:

```bash
cargo build --release -p rshogi-usi
```

## Usage

Run the engine directly:

```bash
rshogi-usi
```

The engine will start in USI mode, waiting for commands from stdin.

`rshogi-usi --source-version` は USI を始めずに、ビルドしたソースの版を `source-version <版>` の 1 行で出して終わります。
`book_mine tree` が別マシンの読みを同じ条件か確かめるのに使います。

- 版の本体は、エンジンのソース (`crates/rshogi-core`・`crates/rshogi-book`・`crates/rshogi-usi`・ルートの `Cargo.toml`・`Cargo.lock`) の
  HEAD の git の tree / blob の id をまとめた id です。tools や docs だけの commit では変わりません
- そのソースに commit されていない変更 (追跡しているファイル) があれば `-dirty` が付きます
- 有効な feature のうち、探索・評価の結果を変えないと確かめたもの以外が `+` 以降に名前順で付きます
  (判定は `crates/rshogi-core/build/result_features.rs` と `crates/rshogi-usi/build/source_version.rs`。新しい feature は付く側)
- git が無い・失敗する (`safe.directory` で拒否される等)、または git の作業木の最上位でビルドしていなければ `unknown` です
- CPU 向けの最適化 (target-cpu・SIMD・build profile) は版に含めません

探索中の `isready` には、探索を停止せず `readyok` を返します。TT / EvalHash の
クリアやモデル・定跡の準備は待機中の `isready` で行います。`setoption` は USI
仕様に従って探索の停止後に送り、続けて `isready` で設定を反映してください。

### 時間配分の診断ログ

`RUST_LOG=rshogi_core::search::time=trace` を環境変数に指定すると、時間配分と
反復深化の診断情報を stderr に出します。既定では無効で、USI の stdout には出しません。

```bash
RUST_LOG=rshogi_core::search::time=trace rshogi-usi 2> time-trace.log
```

`event=init` は入力時計・option と最初の目安 (`optimum_ms`)・上限 (`maximum_ms`) を示します。
`iteration_start` / `iteration_end` は main thread の反復の開始・終了で、
`iteration_ms` は反復にかかった時間、`aborted` は中断、`main_nodes` は main thread の累積ノード数です。
`score_raw` は内部評価単位で、USI の score cp と同じ尺度とは限りません。
中断した反復の `best_move` / `score_raw` は未確定の値を含み、最終的な `bestmove` と一致するとは限りません。

`factors` は評価下落 (`falling_eval`)・最善手の安定性 (`stability`)・前の安定性
(`previous_stability`)・短縮率 (`reduction`)・変更回数からの延長率 (`instability`) を示します。
`evaluation_reference` にはその反復の最善値と、評価下落に使う前の手の平均値・過去反復値を内部単位で出します。
最初の探索では前の手の平均値が未設定の番兵値で、評価下落の係数が上限になる場合があります。
`iteration_budget` の `target_ms` は補正後の目標時間、`nodes_effort` は最善手の累積ノード比率の
100000 倍です。秒読みの使い切りでは補正係数を使わないため `factors` は出しません。

`deadline_request` は終了予約の要求で、`reason` は目標超過 (`target`)・上限超過 (`maximum`)・
ノード集中 (`nodes_effort`)・ponderhit 後の終了要求 (`ponderhit`) の区別です。
`deadline` の `deadline_ms` は丸め後の終了予定で、`stop` はその期限や反復境界の閾値等による停止判定です。
stop 要求は `reason=external` として記録します。組み込みの解析セッションでは解析予算の終了もこの理由に含みます。
同じ要求が複数の判定箇所で記録されることもあります。
要求が ponder 中なら直ちに期限を作らず、hit 後に予約します。目標と上限を超えたことが、
同じ時刻の即停止を意味するわけではありません。

`elapsed_ms` と `deadline_ms` は go 開始から、`effective_elapsed_ms` は ponderhit 後 (hit 前は go 開始) からの経過です。
通常 go では同じ基準になります。ログには時間管理の判定を記録し、詰み発見などによる
すべての探索終了を分類するものではありません。ログの出力時間も探索時間に含まれるため、
診断を有効にした実行を速度比較の根拠には使わないでください。

### 局面の設定 (`position`)

`position startpos [moves ...]` または `position sfen <SFEN> [moves ...]` で局面を設定します。
SFEN の構造・駒の枚数と、指し手列全体の構文・合法性を検証し、すべて問題がない場合だけ局面と対局履歴を更新します。
不正な SFEN、不正な指し手の構文・移動・成り・駒打ち、自玉を王手にさらす手、打ち歩詰めなどを検出すると、
標準出力へ `info string Error parsing position: ...` を出力し、直前の正常な局面・履歴・
ponder 用の局面コマンドを保持したまま次のコマンドを受け付けます。
SFEN の手数は正の整数で、省略時は 1 です。指し手の末尾に余分な文字がある場合もエラーです。
詰将棋などで使う玉のない SFEN や駒数の少ない SFEN も受理します。玉は先手・後手それぞれ0〜1枚とし、
同じ側の玉が複数ある SFEN は拒否します。指し手の検証では、
自玉がなければ王手回避・玉の移動・ピンの制約を、相手玉がなければ打ち歩詰めの制約を適用しません。
駒の動き・成り・持駒・二歩・行き所の制約と、盤上の相手玉を取る手の禁止は維持します。
入力時点で手番でない側の玉が王手されていても受理し、各着手後の実際の王手状態を履歴に記録します。
王手になる歩打ちは、既存の王手も含めてすべて解消できる合法な応手がある場合だけ受理します。

有限パス権の拡張は `position startpos [passrights <先手> <後手>] [moves ...]` の形式で、
`sfen` の後にも指定できます。明示する値はそれぞれ 0〜15 とし、両方が必要です。
`PassRights` が有効なら省略時は `InitialPassCount` を使い、無効なら検証後の値を適用しません。
`moves` 内の `pass` / `0000` は、パス権が有効で残数があり、手番側が王手されていない場合だけ受理します。

### USI Options

| Option | Description | Default |
|--------|-------------|---------|
| `Threads` | Number of search threads (`go nodes N` limits the total across all threads) | 1 |
| `NumaPolicy` | `none` / `auto`。`auto` は Linux で使える CPU が 2 つ以上の NUMA node にまたがるときだけ、探索スレッドを CPU 数に比例して node に割り当てて node の CPU 集合に固定し、NNUE の重みの写しを node ごとに 1 つ持つ。写しはプロセスごとの私有ヒープに置くので、重みの大きさ × node 数のメモリを余分に使い、プロセス間で重みを共有メモリに置いていてもその分は減らない。置換表・EvalHash・スレッド間で共有する履歴は今までどおり 1 つを共有する。置換表は isready (`USI_Hash`・`Threads` の変更後) で空にし、スレッド数に比例した大きさの区間に分けて各 node のメモリに置く。node が 1 つのとき・Linux 以外では `none` と同じに振る舞い、`info string` で理由を出す。写しは isready (評価関数・Threads の変更後) で作り直す。写しを作れなかったときは理由を出して `none` と同じに戻り、再び `setoption name NumaPolicy value auto` を送るまで無効のまま。写しは同じ値なので評価値は `none` と変わらない | none |
| `USI_Hash` | Hash table size in MB | 256 |
| `EvalHash` | Evaluation hash size (MiB, 0 for an empty table) | 256 |
| `UseEvalHash` | 評価値ハッシュを使用する（false の場合は `EvalHash` テーブルの確保も省略する） | false |
| `EvalHashLargePages` | Attempt Large Pages allocation for EvalHash (false uses a regular Vec allocation) | true |
| `NetworkDelay` | Network delay compensation (ms) | 0 |
| `NetworkDelay2` | Additional delay for uncertain situations | 0 |
| `NodesTime` | 0 以外の値 N を設定すると 1 ms を N 局面と数え、持ち時間・秒読み・加算時間を探索した局面数で管理する。マシンの処理速度や負荷にかかわらず、同じ持ち時間・同じ局面で同じ手を指す (1 スレッドで置換表をクリアした条件)。持ち時間は対局の最初の `go` の値から初期化し、以後は GUI が送る残り時間を使わない (`usinewgame` または値の変更時に再初期化する)。値は実際の NPS ÷ 1000 より十分小さくする (大きいと GUI の時計で時間切れになる)。`go movetime` も局面数で数える (`movetime` × N 局面で止まる)。`go ponder` と定跡で指した手は残り時間から引かず、加算時間も足さない。停止の判定は 512 局面ごとで、`GameMateThreads` の詰み探索は使わない。対局ツールの `--nps-scaling` (時計の補正が二重にかかる) および `USI_Ponder` とは併用しない | 0 |
| `SoftStopVotePct` | 0 以外なら、複数スレッドによる持ち時間制の探索で、各スレッドがそれぞれの最善手の安定度から目安時間に達したかを判定し、達したスレッドが全体のうち指定した百分率以上 (切り上げ) になったときに探索を止める (50 で過半数)。main スレッドも 1 票として数え、最大時間による打ち切りは従来どおり main だけで判定する。探索する補助スレッドがないとき (1 スレッドなど)、`go ponder`、`go rtime`、秒読みを使い切る局面でも従来どおり main だけで判定する。ネイティブ版のみ。0 は main だけで判定 | 0 |
| `EvalFile` | NNUE model path | `eval/nn.bin` |
| `LS_BUCKET_MODE` | LayerStacks の外部 routing 設定。`progresskpabs`、`progresskpabsq16`、`kingrank9` | 未設定 |
| `LS_PROGRESS_BUCKETS` | 進行度 routing の bucket 数。1〜64、0 は未設定 | 0 |
| `LS_PROGRESS_COEFF` | 進行度係数のファイルパス | 未設定 |
| `SPSAParamsFile` | 探索・net の SPSA の値のファイル (`.params`)。`<auto>` なら実行ファイルと同じフォルダの `spsa.params` を読む。build に焼き込んだ値 ([ビルドガイド](../../docs/build.md#spsa-の値を焼き込む)) より優先する。`fixed-search-params` の build では、探索の値は変えられない | `<auto>` |
| `SPSA_*` | 探索定数の調整用。値を焼き込んだ build では広告しない (`setoption` での指定は受け付ける。[`fixed-search-params` の build](../../docs/build.md#探索係数を固定して速くする-fixed-search-params) では、焼き込んだ値と違う指定を適用しない) | 各定数の既定値 |
| `SPSA_NET_*` | LayerStacks net coefficient delta advertised by `--spsa-net-spec`。値を焼き込んだ build では広告しない | 0 |
| `TreeSamplePpm` | `--features search-tree-sample` で build したときだけ広告する。探索木で静的評価を実際に計算した局面を採取する確率 (100 万分率、0〜1000000)。採取するのは、王手でなく、静かな合法手があり、SEE が正の取る手と SEE が 0 以上の成る手がない局面だけ。0 なら採取しない。通常の探索だけが対象で、`go mate` と定跡で指した手は採取しない。1 回の `go` で保持できる標本は 524,288 局面までで、超えた分は探索の後半の局面から捨てる。1 億ノードの探索なら 16000 前後までにする。採取するのは探索の main スレッドだけ | 0 |
| `TreeSampleOut` | 採取した局面の保存先フォルダ。プロセスごとに `tree-sample-<pid>-<ファイルを作った時刻>.psv` を新しく作って書き、256 MiB に達したら閉じて次のファイルに移る (複数のマシンが同じフォルダへ書いても、別のファイルになる)。PSV (40 byte) の評価値は、採取時に使用中の評価関数で計算した静的評価値 (手番側から見た内部の値。0 は値なしを表すので、ちょうど 0 の局面は 1 と書く)。指し手・勝敗は 0。学習に使う評価値は [rescore_psv](../tools/docs/rescore_psv.md) で付け直す。`go` ごとに `info string tree_sample written=… drawn=… accepted=… dropped_full=…` を `bestmove` の前に出す。`dropped_full` が 0 でなければ `TreeSamplePpm` が高すぎる。書き込みに失敗したら警告を出して標本を捨て、ファイルは最後に成功した位置まで戻す。戻すことにも失敗したときは、その旨の警告を出して以後は書かないので、ファイルの末尾を確かめること。NFS・sshfs などのマウント先も指定できるが、書き込みが止まると `bestmove` も `stop` も止まる (ローカルに書いて、閉じたファイルを別途転送するほうが安全)。`TreeSamplePpm` が 0 のとき、または `TreeSampleOut` が未設定のときは採取しない | 未設定 |
| `TreeSampleSeed` | 採取に使う乱数シード。`go` ごとに別の乱数列になる。0 ならプロセスごとに時刻と pid から決める。0 以外なら、同じシードで同じ順に同じ局面を静的評価したときに同じ局面を採取する (並列探索や時間で止める探索では評価順が変わる) | 0 |
| `MateHashMB` | `go mate` (df-pn) の置換表サイズ (MB) | 64 |
| `MateThreads` | `go mate` で 1 局面を解くスレッド数。置換表を全スレッドで共有する。最初の 1 万ノードは 1 スレッドで解き、決まらなければ並列に切り替える (易しい局面は変わらない)。2 以上では難しい問題が速くなる (8 スレッドで 2〜3 倍程度) が、読むノード数は決定的でなくなる | 1 |
| `GameMateThreads` | 通常対局の詰み探索に使う最大スレッド数。0 で無効。ネイティブ版のみ | 0 |
| `MateShortest` | `go mate` の手順の求め方。`Off` (通常: 詰むかどうかを速く調べる。手順は最短とは限らない)、`Tsume` (最短手順 (詰将棋ルール): 無駄合いを数えず、同手数なら駒余りを避ける)、`All` (最短手順 (全応手): 合駒をすべて受け方の応手として数える)、`Estimate` (作意推定: 詰将棋ルールの正解手順を、最短と証明せずに速く推定する)。詳細は下の「詰み探索」。詰み・不詰の判定はどれも同じで、最短手順は求める分だけ時間がかかる | Off |
| `MateRecapturableFutile` | `MateShortest` の `Tsume` と `Estimate` で、受け方が取り返せる合駒も、詰みが延びなければ無駄合いとする。詳細は下の「最短手順」を参照 | false |
| `MateMode` | `go mate` の進め方。`Speed` (速さ優先、不詰の多い詰めろ判定向け: 置換表は局面の完全一致だけ、子の初期値も見積もらない)、`Power` (解く力優先: 証明駒・反証駒で持駒違いの局面に流用し、子の pn/dn の初期値を局面から見積もり、攻め方の局面の dn を WPNS で数える。詰む問題・長手数・難問でノードが減り、少ない置換表で解ける問題が増えるが、1 ノードあたりは重く不詰の判定ではノードが増える) | Power |
| `DeclarationThreads` | `go declaration` のスレッド数。ネイティブ版のみ (以下の `Declaration` を含む設定も同じ) | 1 |
| `GameDeclarationThreads` | 通常対局の入玉宣言探索に使う最大スレッド数。0 で無効 | 0 |
| `DeclarationHashMB` | 入玉宣言探索の置換表と証明の記録に使うメモリの目安 (MB)。全スレッドの合計で、`USI_Hash` とは別に確保する。探索の履歴表 (1 スレッドあたり約 90 MB) は含まない。`DeclarationThreads` を増やすときは一緒に増やす | 256 |
| `DeclarationEvalFile` | 入玉宣言探索だけが使う NNUE モデルのパス。空なら `EvalFile` の評価関数を使う | 空 |
| `DeclarationFvScale` | `DeclarationEvalFile` の評価関数の FV_SCALE。0 なら自動判定。探索部の `FV_SCALE` は使わない | 0 |

`PassRights` / `InitialPassCount` / `PassMoveBonus` / `PassRightValueEarly` / `PassRightValueLate`
configure the optional finite pass-rights rule. The position and move generation support it in
every build, and `PassMoveBonus` always applies. The search adds the pass-rights term
(`PassRightValueEarly` / `PassRightValueLate`) and uses PASS in null-move pruning only when the
engine is built with the `search-pass-rules` feature (off by default, also in `cargo xtask build`
presets). Without it the engine prints a notice when `PassRights` is turned on.

`SPSA_NET_*` options are loaded from the model again and applied at the next `isready`,
`usinewgame`, or `go`; changing several options therefore causes one reload.

tatara の `--bucket-mode spec --bucket-spec <axes>` で出力した LayerStacks ネットは、
`EvalFile` に指定するとネットの `ls_bucket=` に従って bucket を選びます。
軸は `+` 区切りで 1〜3 個、左端が最上位桁です。各軸の bucket 数の積は
最大 64（PSQT 付きは最大 32）で、ネットに格納された出力 bucket 数と一致する必要があります。
たとえば `ls_bucket=handmajor4+ownking:2/3/7+oppking:2/3/7` では 64 個になります。
`LS_BUCKET_MODE`、`LS_PROGRESS_BUCKETS`、`LS_PROGRESS_COEFF` は未設定にしてください。
いずれかに値が設定されている場合は `isready` がエラーになります。
`ls_bucket=` を持たない LayerStacks ネットでは、学習時の routing を USI オプションで指定します。

### オプションを固定するファイル (`engine_options.txt`)

実行ファイルと同じフォルダに `engine_options.txt` を置くと、`isready` のたびに読み、書かれたオプションを適用して固定します。
評価関数とその設定を一緒に配るときに、GUI で設定しなくても正しく読めるようにするためのものです。

```text
# 「名前 値」「名前=値」、または usi の応答と同じ「option name 名前 type 型 default 値」で書く
EvalFile eval/nn.bin
FV_SCALE=14
LS_BUCKET_MODE progresskpabsq16
```

- 固定したオプションは、その後の `setoption` では変わりません (`info string ... setoption ignored` を出す)。
  GUI の設定より常にファイルが優先されます。`SPSA_*` を固定した場合は、`SPSAParamsFile` や `spsa.params` でも変わりません。
  値を焼き込んだ build は `SPSA_*` / `SPSA_NET_*` を `usi` で広告しませんが、このファイルでは固定できます。
  `fixed-search-params` の build では、焼き込んだ値と違う `SPSA_*` は適用せずに知らせます (`SPSA_NET_*` は固定できます)。
- ファイルの値を書き換えると、次の `isready` で反映します。行やファイルを消しても、固定はエンジンを起動し直すまで残ります。
- 同じ名前が複数行にあれば最後の行を使います。値が `usi` で示す型・範囲に合わない行は警告して飛ばします (固定もしない)。
- `EvalFile` / `DeclarationEvalFile` / `LS_PROGRESS_COEFF` / `SPSAParamsFile` / `BookDir` / `BookExploreFile` の相対パスは、
  `engine_options.txt` のあるフォルダからのパスとして読みます (`BookFile` は今までどおり `BookDir` からのパス)。
- 名前の大文字・小文字は区別しません。知らない名前や読めない行も `info string Warning` を出して飛ばします。
  `=` を使うと `Skill Level=10` のように空白を含む名前も書けます。空行と `#`・`//` で始まる行は読みません。
- `engine_options.txt` は実行ファイルと同じフォルダから読みます。GUI が設定するカレントフォルダに依存しません。
- 対局・SPRT のツールで動かすときも読まれ、ツールが送る `setoption` より優先します。
  `book_mine` / `book_extend` / `book_rescore` / `rescore_psv` / `spsa` と `gensfen` (外部エンジン) は、条件の指紋や入力の保護が
  実際の設定を表さなくなるので、エンジンの隣にこのファイルがあるとエラーで止まります。

## 通常対局での補助詰み探索

`Threads=2`、`GameMateThreads=1` なら、時計付きの通常探索で、合法な王手候補があるときに最大1スレッド分を詰み探索に割り当てます。通常探索には最低1スレッドを残します。`Threads=1` では起動しません。詰み探索は `MateMode` と `MateHashMB` を使います。詰みの最短性は要求せず、`MateThreads` と `MateShortest` は従来の `go mate` に適用します。

対局履歴と `MaxMovesToDraw` の上限（512 手の対局では `512` を設定）を使って相手の全合法応手を検証し、期限内に結果が出れば詰み手を返します。検証が間に合わない場合や中断時は通常探索の結果を返します。割り当てを決めるのは着手の探索開始時です。キューに残った古い詰み結果が次の探索の着手に反映されることはありません。持ち時間付きの対局で使い、`ponder`、固定深さ・固定ノード、MultiPV、トライルールでは起動しません。既定値は `0` です。

## 詰み探索 (`go mate`)

USI 仕様の `go mate` に df-pn 詰み探索で応答します。通常探索 (`bestmove`) とは別の応答です。

```text
go mate <ミリ秒>      # 制限時間つき
go mate infinite      # stop まで (go mate だけ、または 0 ミリ秒も同じ)
```

| 応答 | 意味 |
|------|------|
| `checkmate <手順>` | 手番側が王手を続けて詰ませる手順 (USI 表記、空白区切り)。最短とは限らない (最短手順モードでは正解手順) |
| `checkmate nomate` | 詰まない (攻め方の手はすべて王手、受け方は合駒・不成を含む全応手で判定) |
| `checkmate timeout` | 判定できなかった (制限時間・`stop`、探索深さの上限 2048 手 (wasm では 1024 手)、詰み手順の復元失敗)。不詰の意味ではない |
| `checkmate notimplemented` | 扱えない局面 (受け方 (手番でない側) の玉が無い、手番でない側が王手されている) |

- 問題は「与えられた局面から手番側が詰ませるか」として解きます。`position ... moves ...` の
  手順 (対局履歴) は見ず、探索中に同じ局面へ戻る手順 (連続王手の千日手を含む) は攻め方の失敗として扱います。
- 手番側が王手されている局面も、王手を外しつつ王手をかける手 (逆王手) から解きます。
- 打ち歩詰めの歩打ちは攻め方の手になりません。
- 攻め方の玉が無い局面 (詰将棋) も解きます。余った駒を受け方の持駒にする詰将棋の約束は、SFEN の受け方の持駒として書きます。
- 局面の同一性は 64bit のハッシュキーで判定します。
- 約 1 秒ごとに `info time <ms> nodes <n> nps <nps>` を出力します。
- 「詰めろ」の判定には、手番を相手に渡した局面 (SFEN の手番を反転) を送ります。
  手番側が王手されている局面は手番を反転できないので、呼ぶ側で除いてください。

### 最短手順 (`MateShortest`)

`setoption name MateShortest value <Off|Tsume|All|Estimate>` で、`checkmate <手順>` で返す手順の求め方を選びます。

| 値 | 呼び名 | 手順 |
|---|---|---|
| `Off` (既定) | 通常 | 詰むかどうかを速く調べる。手順は最短とは限らない |
| `Tsume` | 最短手順 (詰将棋ルール) | 詰みを証明した後に、詰将棋のルールでの正解手順を求める (下記) |
| `All` | 最短手順 (全応手) | 詰みを証明した後に、合駒を含むすべての応手を受け方の手として数えた最短手順を求める。駒余りは比べない |
| `Estimate` | 作意推定 | 詰みを証明した後に、`Tsume` と同じ無駄合いの数え方で正解手順を推定する (下記)。最短とは限らない |

最短手順 (`Tsume` / `All`) では、攻め方は王手を続けて最短の手数で詰まし、受け方は最も長く逃れる応手を選びます。
`Tsume` ではさらに次の規則を使います。

- 無駄合いは受け方の手として数えません。無駄合いは、合駒 (駒打ち、中合いを含む) のうち、
  王手している駒が取ったときに受け方がその駒を取り返せず、取った駒を受け方の持駒に戻した局面の詰み手数が、
  駒打ち以外の応手で逃れたときの詰み手数 (無ければ 0) 以下になるものです。
  合駒とそれを取る 2 手が挟まるだけの合駒が無駄合いで、既定では、合駒を取った駒を取り返せるものと、
  取った後の詰みが長くなるものは有効な合駒として数えます。
  移動合いは無駄合いとしません。手順の最後の局面には、受け方の無駄合いだけが残ることがあります。
- `MateRecapturableFutile` を `true` にすると (既定は `false`)、取った駒を取り返せる合駒も、取った駒を受け方の持駒に
  戻した局面 (取り返しも応手に含む) の詰み手数が、駒打ち以外の応手で逃れたときの詰み手数以下なら、無駄合いとします。
  取り返されて詰みが長くなる合駒と、駒打ち以外の応手がないときの取り返せる合駒は、そのまま有効な合駒として数えます。
  2 手延びるだけの合駒を数えない作品の手数に合わせるための設定です。
- 受け方の応手で手数が同じなら、詰上りで攻め方に持駒が余らない方を選びます (攻め方も、最短の王手の中から
  持駒が余らない手順を選びます)。

`Estimate` (作意推定) は、`Tsume` が最短であることの証明 (手数を 2 手縮めると詰まないこと) に使う探索を、
手ごとのノード数の予算 (10 万ノード) で打ち切ります。攻め方は予算内で縮められる限り短い王手を、受け方は
予算内で縮めても最も長く逃れる応手を選びます。長手数の作品では `Tsume` より桁違いに速く、多くは同じ手順に
なりますが、正解とは限りません。攻め方の詰みを縮めきれなければ正解より長く、受け方が実は短く詰む応手を
選べば正解より短い手順になります。置換表 (`MateHashMB`) が小さいと外れやすくなります。駒余りの比較はしません。

`Tsume` も内部で先に作意推定をして、その手数で詰むことと 2 手短くは詰まないことを証明します
(推定が外れていれば従来どおり 2 手ずつ縮めて証明します)。結果は推定によらず最短手順です。

`Tsume` / `All` / `Estimate` のどれでも次のとおりです。

- 余詰・変同は報告しません (手順のどれか 1 つを返します)。`Tsume` の手順の余詰・非限定・変同は、`mate_bench` の
  `--check-work` で調べられます ([使い方](../tools/docs/mate_bench.md))。
- 手順を求め終わる前に制限時間・`stop` に達したら `checkmate timeout` です (`Tsume` の無駄合いの判定と
  駒余りの比較も読み切るまで続けます)。
- 手順を求める段階のうち、最短であることを証明する探索 (`Tsume` の 2 手短くは詰まないことの証明など) と、
  推定 (`Estimate` と、`Tsume` の途中の推定) で詰みを縮める探索は `MateThreads` のスレッド数で解きます。
  手順を選ぶ探索は 1 スレッドで解きます。

## 入玉宣言探索 (`go declaration`)

手番側が、相手のどの応手に対しても入玉宣言勝ち (または詰み) にできることを証明する探索です。
王手の連続だけを調べる `go mate` と違い、王手でない手も含めて宣言までの手順を探します。ネイティブ版だけで使えます。

```text
go declaration <ミリ秒>      # 制限時間つき
go declaration infinite      # stop まで (go declaration だけ、または 0 ミリ秒も同じ)
```

| 応答 | 意味 |
|------|------|
| `declaration <手順>` | 証明できた。手順は USI 表記の空白区切りで、宣言で終わるなら最後が `win`、詰みで終わるなら詰ます手。最短とは限らない |
| `declaration notfound` | 攻めの候補を調べ尽くしても証明できなかった。宣言勝ちが無いことの証明ではない。千日手か `MaxMovesToDraw` の手数で既に終わっている局面でも返す |
| `declaration timeout` | 制限時間か `stop` までに証明できなかった |
| `declaration notimplemented` | 扱えない規則か局面 (`EnteringKingRule` が点数法でない、玉が 2 枚そろっていない、手番でない側が王手されている、パス権が有効) |

- 攻めの手は評価関数の読みで候補を絞り、相手の手は合法手を全部調べます。返す手順は、証明した勝ち方を別にたどって確かめたものです。
  局面の同一性は 64bit のハッシュキーで判定します。
- 評価関数を使うので、`isready` を済ませてから送ってください。
- 宣言の条件は `EnteringKingRule`、手数の上限は `MaxMovesToDraw` に従います。`position ... moves ...` の手順は千日手を避けるために使います。
- 複数スレッドでは、同じ局面でも結果と手順が毎回同じとは限りません。
- 約 1 秒ごとに `info time <ms> nodes <n> nps <nps>` を出力します。

### 通常対局での宣言探索

`GameDeclarationThreads` を 1 以上にすると、時計付きの対局で、宣言が近い局面だけ `Threads` のうちの最大その数を宣言探索に回します。
通常探索には最低 1 スレッドを残すので、`Threads=1` では起動しません。`GameMateThreads` と併用でき、足りないときは詰み探索が先に取ります。

始めるのは、手番側の玉が敵陣にあり、敵陣の駒が 8 枚以上、点数の不足が 5 点以内で、前の手の評価値が 1500 以上優勢なときです。
期限内に証明できたら通常探索を止めてその手を指し、`info string game declaration verified: ...` を出力します。証明できなければ通常探索の手を指します。
証明した勝ち方は次の手でも使います。`position` は `startpos` か、手数 1 の `sfen` に続けて全部の指し手を送ってください
(途中の局面から始めると千日手を数えられないので起動しません)。`ponder`、固定深さ・固定ノード、`NodesTime`、MultiPV では起動しません。

### 専用の評価関数

`DeclarationEvalFile` を指定すると、入玉宣言探索だけが別の評価関数を使います。通常探索の評価値は変わりません。

- 使っている build が読める構造の評価関数に限ります。読めなければ `isready` でエラーになります。
- LayerStacks の評価関数では、`LS_BUCKET_MODE` などの bucket の設定を探索部と共通に使います。合わない設定なら `isready` でエラーになります。

## Allocation diagnostics

Build with `cargo build --profile production -p rshogi-usi --features allocation-stats`
(select your usual edition features when using a specialized engine). Each actual
search prints five `info string allocation_events` lines before any `bestmove` output
(also when a replacement `go` suppresses the previous search's `bestmove`). The feature
is disabled by default. The optional `tracking-allocator` dependency provides a
safe callback API over `System`. Its wrapper adds allocation metadata and handles
reallocation by allocating, copying and freeing. Use the normal build for timing:
the diagnostic build changes allocator behavior as well as adding counter overhead.

The reported interval starts immediately before `Search::go` and ends after it
returns, including helper searches. It excludes model loading, `position`, thread
creation in the USI layer, diagnostic printing, and `bestmove` formatting. Book
hits do not enter this interval and produce no allocation report.

| Phase | Allocation call sites |
|-------|-----------------------|
| `Setup` | Main thread `Search::go` outside the nested scopes, including final result assembly |
| `Iteration` | Main/helper iterative deepening, root list initialization and iteration bookkeeping |
| `Tree` | Main/helper root search and its descendants, including root/PV bookkeeping |
| `Output` | Public PV validation/copy and USI info callback, plus final info assembly |
| `Other` | Unscoped work anywhere in the process during the interval, including helper preparation and concurrent protocol input |

`allocated` and `deallocated` count callback events, not individual `System` API
operations. Zeroed allocation produces one allocation event; reallocation produces
an allocation event for the full new size and a deallocation event. `object_bytes`
sums requested object sizes, excluding wrapper metadata, not live memory or net
growth. These events are not directly comparable to direct allocator-operation
counts. Tracking starts at program entry; frees for allocations made before
tracking was enabled are not reported. Classification uses the phase of each call, so a free may
occur in a different phase from its allocation. Counters are process wide and
helper threads set their own scopes; concurrent searches in one process would
overlap. Native OS allocations bypassing Rust's global allocator are not counted.
The core feature only supplies scopes/counters: a library consumer must install
its own recording allocator. Compare fixed-depth searches with the same model,
options and thread count, and retain cold and warm searches separately.

## TT の page 配置表示

ページ配置は `info string` に続く JSON の `message` に出力します。Windows の TT では
`MEM_LARGE_PAGES` による確保に成功すると `Large Pages are used.`、確保を試みて
通常ページへ切り替わると `Large Pages were attempted; fell back to regular pages (<reason>).`
を表示します。Windows の最初の表示は、初回の `isready` で設定を適用した後、`readyok` の前です。

Linux/Android では `MADV_HUGEPAGE` 要求に成功すると
`Huge-page hint requested; actual page backing is managed by the OS.` を表示します。
ヒント要求は実際の huge-page backing を保証しません。
以降はページ配置の種別が変わったときに表示し、同じフォールバック種別で理由だけが変わった場合は
表示を省きます。ヒント付きの確保から通常ページに戻ると `The TT now uses regular pages.`
を表示します。

core の `uses_large_pages()` / `Search::tt_uses_large_pages()` は Windows の明示確保だけを
表します。Linux/Android のヒント要求の成否は `huge_page_hint_requested()` /
`Search::tt_huge_page_hint_requested()` で確認できます。

EvalHash も同じ形式で、Windows では `EvalHash: Large Pages are used.` または
`EvalHash: Large Pages were attempted; fell back to regular pages (<reason>).` を表示します。Linux/Android は
`EvalHash: Huge-page hint requested; actual page backing is managed by the OS.` です。
ページ配置の報告後に、ヒントや Large Pages の要求を伴わない通常ページへ切り替わると
`EvalHash: Regular pages are used.` と表示します。`EvalHash=0` で表が空の場合は表示を省きます。

`EvalHashLargePages=false` と `true` は同じバイナリで切り替えられます。
Windows で初回から `EvalHashLargePages=false` の場合、Large Pages の確保を試みず通常ページを使用し、
配置表示は出しません。変更時は現在確保済みのサイズでキャッシュを再確保し、サイズ変更後も設定を保持します。
初期状態の EvalHash は最初の `isready` の `readyok` の前に確保します。`isready` を省略した場合は
最初の `go` の直前に確保し、Windows のページ配置表示は初回の `isready` から有効になります。
Windows の Large Pages は非ページングメモリを使います。既定サイズでは、各プロセスにつき
TT 256 MiB と EvalHash 256 MiB、定常時は計 512 MiB の確保を試みます。
TT の取り直しでは旧 TT の解放前に新 TT を確保するため、瞬間最大は旧 TT + 新 TT + EvalHash
（既定サイズでは 768 MiB）です。複数プロセスではそれぞれの合計容量が必要です。
EvalHash の取り直しでは旧表を先に手放してから新表を確保します。
ライブラリの `EvalHash::new` / `Search::new` / `Search::new_with_eval_hash` は通常ページが既定で、
Large Pages は明示指定時だけ要求します。`rescore_psv` などのツールの既定動作は変わりません。

## mimalloc (`mimalloc`)

既定で無効の `mimalloc` は、エンジン binary の global allocator を
[mimalloc](https://github.com/microsoft/mimalloc) に置き換えます。
`libmimalloc-sys` が C のソースをビルドするため、有効にするには C コンパイラが必要です。
`mimalloc` 0.1.52 / `libmimalloc-sys` 0.1.49 は既定で mimalloc v3 系 (3.3.2) をビルドします。

```bash
# preset edition に mimalloc を追加して build
# → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc に配置
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc
```

`--features` の仕様と binary の命名規則は [`docs/build.md`](../../docs/build.md) を参照してください。
xtask を使わない場合は cargo に直接指定します。

```bash
cargo build --profile production -p rshogi-usi --no-default-features \
  --features edition-layerstacks-halfka_hm_merged-1536x15x32-none,mimalloc
```

固定 depth の探索（MultiPV 1 と 3）では、既定 build と nodes / score / bestmove / PV が
一致することを確認しています。時間制限つきの探索は、速度差の分だけ到達 depth が変わりえます。

`allocation-stats` も global allocator を設定するため、同時には指定できません。
library (`rshogi-core`) の allocator は変えません。

Windows / Ryzen 9 9950X3D2 で、同一 binary のまま allocator だけを切り替えた 1 thread の
探索区間の比較（上記の版、4 局面 × 5 秒 × 64 探索を 4 回）では、NPS が +0.20〜+0.42%、
cycles/node が −0.19〜−0.36% でした。複数 thread と他の OS では計測していません。

## License

GPL-3.0-or-later License

## 参考・影響 / Acknowledgements

本プロジェクトは将棋エンジン [YaneuraOu](https://github.com/yaneurao/YaneuraOu) およびチェスエンジン [Stockfish](https://github.com/official-stockfish/Stockfish) を参考にしています。
アルゴリズムや評価のアイデアに影響を受けていますが、実装と構成は独自です。
詰み探索 (`go mate`) の df-pn は [KomoringHeights](https://github.com/komori-n/KomoringHeights) の設計
(子の局所展開、TCA、経路依存の不詰の扱い) を参考にしています。

### TT書き込み診断 (`tt-write-stats`)

`--features tt-write-stats` を付けた診断ビルドは、実際に探索した `go` の終了時に1行の
`info string tt_write_events` を出力します。定跡ヒットで探索を省略した場合は出力しません。
通常ビルドでは無効です。
共有TTを使う全workerの `ProbeResult::write` の探索前後差分を報告します。

- `attempts`: 格納操作数。書き込み直前に再loadしたslotを分類します。
- `empty` / `same_key16` / `different_key16`: 空、使用中で短縮キー一致、不一致。合計はattemptsです。
- `payload_accepted` / `payload_retained`: move以外のkey/depth/gen/bound/value/evalの採用・保持。
  合計はattemptsです。同じ値を再採用した場合もacceptedに含みます。
- `same_key16_same_depth_accepted`: 使用中slotで短縮キーと深さが同じ採用。
- `move_only_changed` / `unchanged`: payload保持時にmoveが変わった・変わらなかった数。
  合計はpayload_retainedです。

短縮キーは16bitのためfull key一致や衝突は判別できません。snapshotは複数項目を同時には
読みません。core APIではwriter停止後に読み、同じTTのsnapshot同士を `since` で比較してください。
`clear` / `resize` は診断の累積値をリセットしません。別のTTの値とは差分を取れません。
並行writerに上書きされたか、実際に最後まで保持されたentry数は分かりません。
浅い保存でも世代・Exact・PV条件で採用されるため、retainedを単純な「浅いentry棄却」とは扱いません。
計数はTTごとの固定サイズatomic配列を使い、共有書き込み時の競合・追加コストがあります。
速度比較にはこのfeatureを無効にした通常ビルドを使ってください。
