# book_mine — 定跡の展開と元データの点検

やねうら王形式（YANEURAOU-DB2016）のテキスト定跡 `.db` を開始局面から辿り、定跡が切れる局面を USI エンジンで読んで候補手を追加します。複数の木で読みを共有したり、定跡の元データを点検して対局用のファイルを書き出したりできます。手を追加せずに値だけを逆伝播するときは [book_backprop](book_backprop.md) を使います。

## クイックスタート

手元の定跡を `in.db` として、まず平手から 20 手以内で定跡が切れる局面を最大 10 件確かめます。ここまではエンジンが要りません。

```bash
cargo build --release -p tools --bin book_mine
printf 'startpos\n' > roots.txt
./target/release/book_mine frontier \
  --book in.db --roots roots.txt --max-depth 20 --max-leaves 10 \
  --out leaves.txt --report frontier.md
```

- `leaves.txt` に末端局面が 1 行ずつ並びます。空なら `--max-depth` を増やすか外し、`frontier.md` で辿った結果を確かめます。`--max-leaves` は列挙後の件数を制限します。
- 末端を指定して探索するなら [expand](#expand)、列挙から探索・逆伝播までまとめて行うなら [run](#run) を使います。

次の例では、同じ条件で末端を選び、1 周だけ展開して `mined.db` に保存します。

```bash
./target/release/book_mine run \
  --book in.db --roots roots.txt --max-depth 20 --max-leaves 10 \
  --engine /path/to/usi-engine \
  --engine-option "EvalFile=$SHOGI_DATA/nnue/model.bin" \
  --iterations 1 --work-dir mine_work --out mined.db
```

- `--engine` と `EvalFile` を使うエンジンとモデルに合わせてください。入力と出力は別のパスにし、初回は新しい作業ディレクトリを指定します。
- `mine_work/iter-001/summary.json` ができたら 1 周目は完了です。中断したときは同じコマンドに `--resume` を足します。さらに 1 周進めるには `--iterations 2` にして再開します。

## 目的から選ぶ

| 目的 | 使うコマンド |
|---|---|
| 末端の列挙・探索・逆伝播を繰り返す | [run](#run) |
| 配布先の CPU で指し手生成を試す | [self-check](#self-check) |
| 読みを台帳に残して複数の木で使う | [tree](#tree-台帳を共有する独立した木) |
| 定跡の手を点検して対局用に書き出す | [master](#元データの管理) |
| 外部定跡の形を借り、出口を自分で読む | [borrow](#borrow-大きい定跡の木を借りる) |

以下の例で `book_mine` と書いたところは、ビルドした `./target/release/book_mine` に読み替えてください。

## 定跡を辿るときの局面キー

局面キーは SFEN の ply を除いた盤面・手番・持ち駒の 3 フィールドです。直接キーで見つからない局面は先後反転キーでも引き、反転キーで見つけた手は座標も反転して扱います（`book_backprop` と同じ規約）。

## frontier

開始局面から定跡を辿り、次に探索する末端局面を列挙します。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--book PATH` | 必須 | 入力 `.db` |
| `--roots PATH` | 必須 | 開始局面。1 行 1 局面で `sfen <sfen> [moves ...]` または `startpos [moves ...]`。先頭の `position` は省略可。空行と `#` 行は無視 |
| `--side SIDE` | `both` | 定跡を作る側。`both` は先手用と後手用を両方辿って和集合を取る（`black`・`white`・`both`） |
| `--window CP` | `100` | 相手側局面で `value >= best - window` の手を辿る（0 以上） |
| `--opp-min-count N` | `0` | 相手側局面で `count >= N` の手も value に関係なく辿る。`0` で無効 |
| `--own-eps CP` | `0` | 自分の側局面で `value >= best - own_eps` の手を辿る。`0` は best のみ (同値は全部)（0 以上） |
| `--max-ply N` | `260` | 局面の ply 上限。これを超える子局面は辿らず末端にもしない |
| `--max-depth N` | — | roots からの辿り手数の上限 |
| `--max-leaves N` | — | 出力件数上限。roots からの手数昇順、同値は key 昇順で打ち切る |
| `--out PATH` | 必須 | 末端局面リスト (`sfen <sfen>` を 1 行 1 局面) |
| `--report PATH` | — | Markdown レポート |

```bash
cargo run -p tools --release --bin book_mine -- frontier \
  --book in.db \
  --roots roots.txt \
  --side both \
  --window 100 \
  --out leaves.txt \
  --report frontier.md
```

### 辿り方

開始局面から幅優先で辿ります。訪問済み判定には反転を同一視した局面キーと、「実際の局面の手番が自分の側か」の組を使います。各組で訪問した最小 ply を記録し、より小さい ply で到達した場合は `--max-ply` までの残り手数が増えるため子を再展開します。同じか大きい ply では再訪せず循環でも停止しますが、反転で自分の側と相手側が入れ替わる経路は両方辿ります。`--side both` の場合は先手用と後手用の探索を別々に行い、末端の和集合を取ります。

book 内局面では、合法な候補手の `value` の最大値を `best` として次の手を辿ります。

| 局面の手番 | 辿る手 |
|---|---|
| 自分の側 | `value >= best - own_eps` |
| 相手側 | `value >= best - window`、または `--opp-min-count` が正で `count` がその値以上の手 |

非合法な手 (book の破損) は `best` を決める前に除き、stderr に警告します。非合法手の value が大きくても、合法手の中の best を辿ります。

局面の全候補手が `value=0 depth=0` (`book_from_csa` のラベル無し出力) の局面は未探索局面とみなします。この判定は局面単位だけで行います。1 手単位の `value=0 depth=0` は `book_rescore` の静的評価 (depth 0) や評価値ちょうど 0 と区別できないため、探索済み局面の中の value 0 の手も通常の値として `best` / window / own-eps の計算に使います。

末端は次の 2 種類です。

- 辿った手を指した先の局面が book 内に無い
- book 内の未探索局面

roots が book 外なら root 自身が深さ 0 の末端になります。

### 出力

`--out` には末端局面を `sfen <sfen>` の形式で 1 行ずつ書きます。同じ局面 (反転キーも同一視) は 1 回だけ、roots からの手数昇順 → key 昇順の決定的な順序です。

どちらかの玉が敵陣 3 段内にある末端には入玉フラグを付け、`<out>.entered` に同じ形式で書き出します (`--out` にも含まれます)。入玉局面の探索ラベルは過大評価しやすいため、後段でプレイアウト評価などに回す用途を想定しています。

`--report` には roots 数、辿った book 局面数、末端数 (`--max-leaves` 適用前後)、末端の種類別件数、未探索局面の末端数 (`--max-leaves` 適用前)、入玉フラグ件数、非合法手数、`--max-ply` / `--max-depth` で打ち切った手数、深さ分布を出力します。

## expand

`frontier` で選んだ末端局面を MultiPV で探索し、局面と候補手を定跡に追加します。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--book PATH` | 必須 | 入力 `.db` |
| `--out PATH` | 必須 | 出力 `.db` |
| `--leaves PATH` | 必須 | `frontier` の出力 (形式は `--roots` と同じ) |
| `--engine PATH` | 必須 | USI エンジンの実行ファイル。同じディレクトリに `engine_options.txt` があると探索設定の指紋を作る段階でエラーになる |
| `--engine-option Name=Value` | — | 追加の USI オプション。同名キー（大小文字・前後空白を無視）の重複は起動時に拒否（繰り返し可） |
| `--go "ARGS"` | `nodes 100000` | `go` 引数。MultiPV 探索と `searchmoves` 探索は、1 回の探索が 24 時間でタイムアウトするとエラーになります |
| `--parallel N` | `1` | 並列エンジン数（1 以上） |
| `--multipv N` | `4` | 初回 MultiPV 数（1 以上） |
| `--multipv-delta CP` | `100` | 重複手を除いて K 行以上あり、残った評価値の最大値と最小値の差がこの値以内なら、上限まで K を増やして再探索する。`0` で無効（0 以上） |
| `--multipv-max N` | `16` | MultiPV 数の上限。合法手数も上限になる（--multipv 以上） |
| `--extend-ply N` | `0` | 展開した局面から最善手を N 手辿った局面も展開する |
| `--journal PATH` | 必須 | 探索結果を追記する journal |
| `--resume` | off | `--journal` 内の現設定一致レコードを再利用する |
| `--report PATH` | — | Markdown レポート |

```bash
cargo run -p tools --release --bin book_mine -- expand \
  --book in.db \
  --out expanded.db \
  --leaves leaves.txt \
  --engine /path/to/usi-engine \
  --engine-option "EvalFile=$SHOGI_DATA/nnue/model.bin" \
  --go "nodes 10000000" \
  --parallel 12 \
  --multipv 4 \
  --journal expand.jsonl \
  --resume \
  --report expand.md
```

`book_mine expand` が worker ごとに起動するエンジンの既定値は `Threads=1` / `Hash=256` です。`--engine-option` で上書きできます。`MultiPV` は探索ごとに `setoption` で設定します。MultiPV を 2 以上にしうる設定 (`--multipv` が 2 以上、または `--multipv-delta` が正で `--multipv-max` が `--multipv` より大きい) で、エンジンが `usi` 応答で `MultiPV` オプションを広告しない場合はエラーにします。MultiPV 非対応エンジンでは `--multipv 1 --multipv-delta 0` または `--multipv 1 --multipv-max 1` を指定してください。

### 探索

各末端局面をその局面のまま MultiPV 探索します (子局面の探索はしません)。MultiPV 値は同一探索内の比較なので、ノード内でスケールが揃います。

1. 上限を `--multipv-max` と合法手数の小さい方とし、初回は `K = min(--multipv, 上限)` として MultiPV を K に設定する
2. 探索し、`lowerbound` / `upperbound` 付きの行を除いて MultiPV 番号ごとに最後の確定行を採る。同じ指し手が複数の番号に現れたら、番号の小さい行だけを残す
3. K が上限未満で `--multipv-delta` が正なら、残った行を調べる。K 行以上あり、評価値の最大値と最小値の差が `--multipv-delta` 以内なら、K を `--multipv` 分増やし（上限まで）、新しい K で手順 2 から繰り返す
4. 最後の探索で残った各行の指し手を候補手にする

各行の値は次のとおりです。

| 項目 | 値 |
|---|---|
| 指し手 | その行の PV 初手 |
| `value` | その行の `score` (探索局面の手番側視点)。`score mate N` は `±(30000 - min(\|N\|, 30000))`、cp は `[-30000, 30000]` にクリップ |
| `depth` | その行の `depth`。欠落または 0 の場合は 1 (未探索の印 `value=0 depth=0` と取り違えないため) |
| `ponder` | その行の PV 2 手目 (子局面で合法な場合のみ。無ければ `none`) |
| `count` | `0` |

`go nodes` などで反復の途中に打ち切られると、最終ブロックの行ごとに深さが揃わず、MultiPV 1 行目や value 最大の行がエンジンの `bestmove` と一致しないことがあります。そのため MultiPV の拡張判定は番号順でなく value の最大・最小で行い、`bestmove` は journal に別に記録します。report では、`bestmove` と 1 行以上の MultiPV 行が記録された局面のうち、`bestmove` が採取行にないか、対応する行の value が最大値未満だった局面を数えます。

### 定跡への反映

- book 外の局面は新しい局面として追加します。`sfen` 行は末端局面の ply 付き SFEN です
- book 内の局面 (反転キー一致を含む) は、既存の手の `value` / `depth` / `count` / `ponder` を**変更せず** (既存ラベルの由来を混ぜない)、まだ無い手だけを追加します。反転キーでヒットした局面には反転座標系の手として書きます
- 例外として、未探索局面 (全候補手が `value=0 depth=0`) の既存手はラベルを持たないため、**全ての**既存手に `value` / `depth` を埋めます (`count` / `ponder` は保持)。MultiPV 行にある手はその行の値を使い、MultiPV 行に無い既存手は `go <--go の引数> searchmoves <手>` でその手に限った探索を 1 手ずつ行って値を得ます (値の規約は MultiPV 行と同じ)。0/0 の手が一部だけ残ると、探索済み局面の中の値 0 の手として `frontier` や逆伝播の best になりうるためです。これにより、MultiPV の手が全て既存の未ラベル手と重なる局面も次の `frontier` で未探索局面として再列挙されません
- searchmoves 探索で `bestmove` が指定手 (か `resign`) でない場合は、エンジンが searchmoves に対応していないとみなしてエラーにします。未探索局面を含む book を展開するには searchmoves 対応のエンジンが必要です
- `bestmove` は指定手 (か `resign`) でも、指定手を PV 初手とする確定行が得られない場合 (探索量が小さすぎる、合法手が無い等) は、別のエラーにします
- 未探索局面の既存手のうち非合法な手と `none` 行はラベル付けできず、`value=0 depth=0` のまま残ります (件数を report に出します)。`run` の逆伝播はこれらを局面の best から除きます
- 合法手が無い局面は探索せず、report に記録します
- エンジンが `bestmove win` を返した宣言勝ち可能局面は、book に `win` 相当を入れず候補手も追加しません。report に mate 1 相当の値 (`29999`) で記録します。probe 側は root の宣言判定で処理されます
- エンジンが返した非合法手は追加せず、件数を report に記録します

`--extend-ply N` を指定すると、エンジンの `bestmove` を指した先が book 外なら、その局面も展開します。孤立局面を作らないよう、`bestmove` が採取した MultiPV 行にない場合や非合法な場合は、採取した合法手のうち value が最大の手を選びます。同値なら USI 表記の昇順で最初の手を選びます。これを N 手分繰り返します。

### 探索記録の再利用と決定性

同じ局面キーの入力行は連結して保持します。未探索局面に同じ指し手が複数行ある場合、全ての一致行の value/depth を更新し、それぞれの count/ponder は保持します。

`--journal` は JSON Lines 形式で、探索局面ごとに 1 行 (`key` / `sfen` / `go` / `multipv` / `engine_fingerprint` / `bestmove` / `declaration_win` / `lines` / `multipv_used` / `extensions`) を追記します。`bestmove` は値がない場合、フィールドごと省略します。未探索局面の既存手の searchmoves 探索は `searchmove` に対象手を入れた別レコードで、局面 key と対象手の組で再利用します。`multipv` は `--multipv` / `--multipv-delta` / `--multipv-max` を並べた文字列、`engine_fingerprint` は形式識別子 `content-v1`、`--engine` の basename、バイナリの SHA-256、`--engine-option` の正規化文字列から作ります。

キー名が大文字小文字を問わず `File` / `Dir` / `Path` / `COEFF` で終わるオプション（`EvalFile`、`EvalDir`、`LS_PROGRESS_COEFF` を含む）だけを内容識別の対象とします。それ以外（`Threads` など）は同名のファイルがあっても値を文字列のまま比較します。対象が既存の通常ファイルなら、パス文字列の代わりに内容の `sha256:<hex>` で識別します。対象が既存ディレクトリなら、その直下の通常ファイル（symlink のリンク先を含む）を名前順に並べた（ファイル名・サイズ・内容の SHA-256）のハッシュを使います。ディレクトリ内の壊れた symlink はエラーにします。存在しないオプション値のパスなどは文字列で比較します。ファイルはストリーミングでハッシュ化し、起動時に計算した fingerprint を全 worker・周回で共有します。キー名は保持します。同じパスでも内容が変われば journal と summary の終端・収束キャッシュを再利用しません。同一のネット内容と他のオプションなら、配置パスが異なるマシン間でも journal を再利用できます。ただしエンジンの basename とバイナリの SHA-256 も引き続き一致が必要です。実行中のモデル差し替えには対応しません。

再開をまたぐ journal・終端・収束キャッシュの再利用には、`--engine-option EvalFile=<path>` または `--engine-option EvalDir=<path>`（YaneuraOu）の明示指定が必要です。モデルを識別するオプション名は、大文字小文字を問わず `EvalFile` / `EvalDir` との完全一致だけです。`BookFile` や `LS_PROGRESS_COEFF` なども内容ハッシュの対象ですが、モデル指定には数えません。どちらも指定されていない場合は既定モデルの場所を推測せず、作業ディレクトリに `eval/nn.bin` があっても fingerprint に `model=unidentified` とランダムなプロセス固有 nonce を含め、再開をまたぐキャッシュ再利用を無効化します。stderr に明示指定を促す警告をプロセスごとに一度出します。同じプロセス内では fingerprint を共有します。

内容ハッシュ導入前の journal は新しい fingerprint 形式と一致しないため再利用せず、再開時に対象局面を再探索します。モデル指定のない旧 journal も同様です。

`--resume` は key・`go`・`multipv`・`engine_fingerprint` が一致するレコードだけを再利用します。探索途中でエラーになった場合も、完了した探索は journal に追記済みなので `--resume` で再開できます。

`expand` と `run` は journal に標準ライブラリの排他ファイルロックを取得し、復旧・探索・追記からコマンド終了まで保持します。別プロセスが使用中なら `another book_mine process is using this journal` として失敗します。通常終了・エラー終了では worker 終了後に明示的に unlock し、Unix の別スレッドが生成した子の fork→exec 間の fd 複製にも解放を依存させません。ロックはプロセス強制終了時にも OS が解放し、ロックファイルは残しません。

中断後に同じ journal で `expand` を再開するときは、`--resume` を指定してください。指定しないと末尾を検査せずに追記するため、末尾に改行がないと新しいレコードが前の行につながります。`expand --resume` と `run` は journal の読み込み時に、最終行が不正な JSON（不完全な UTF-8 を含む）だった場合や末尾の改行が欠けていた場合、stderr に警告してその行の先頭まで journal を切り詰めます。先行する正常レコードを再利用し、破棄した探索は再実行できます。最終行以外の不正 JSON はエラーとし、ファイルを変更しません。

出力 `.db` は探索順や worker の完了順に依存しません。局面は key 昇順、手は `value` 降順 → USI 昇順で書き出し、同じ入力と journal からは bit 一致します。出力は一時ファイルへ書き切ってから rename する atomic 書き込みです。

### レポートの読み方

追加局面数 (うち `--extend-ply` 由来)、手を追加した既存局面数、手の追加も値の埋め込みも無かった既存局面数、追加手数、未探索局面で値を埋めた手数と局面数、searchmoves 探索数と journal 再利用数、ラベル付けできなかった非合法な既存手数、MultiPV を拡張した局面数と拡張回数、mate 行数、`bestmove` が採取行にないか、対応する行の value が最大値未満だった局面数、非合法手数、宣言勝ち可能局面 (一覧付き)、合法手の無い局面、探索数と journal 再利用数を出力します。

## run

`frontier` → `expand` → 逆伝播を繰り返します。前の周で値を更新した定跡を次の周の入力に使います。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--book PATH` | 必須 | 1 周目の入力 `.db` |
| `--out PATH` | 必須 | 最終周の book の書き出し先 |
| `--roots PATH` | 必須 | 開始局面。1 行 1 局面で `sfen <sfen> [moves ...]` または `startpos [moves ...]`。先頭の `position` は省略可。空行と `#` 行は無視 |
| `--side SIDE` | `both` | 自分の側 (定跡を作る側の手番)。`both` は先手用と後手用を両方辿って和集合を取る（`black`・`white`・`both`） |
| `--window CP` | `100` | 相手側局面で `value >= best - window` の手を辿る（0 以上） |
| `--opp-min-count N` | `0` | 相手側局面で `count >= N` の手も value に関係なく辿る。`0` で無効 |
| `--own-eps CP` | `0` | 自分の側局面で `value >= best - own_eps` の手を辿る。`0` は best のみ (同値は全部)（0 以上） |
| `--max-ply N` | `260` | 局面の ply 上限。これを超える子局面は辿らず末端にもしない |
| `--max-depth N` | — | roots からの辿り手数の上限 |
| `--max-leaves N` | — | 各周で探索に回す末端局面数の上限。開始局面からの手数順、同じならキー順 |
| `--engine PATH` | 必須 | USI エンジンの実行ファイル。同じディレクトリに `engine_options.txt` があると探索設定の指紋を作る段階でエラーになる |
| `--engine-option Name=Value` | — | 追加の USI オプション。同名キー（大小文字・前後空白を無視）の重複は起動時に拒否（繰り返し可） |
| `--go "ARGS"` | `nodes 100000` | `go` 引数。MultiPV 探索と `searchmoves` 探索は、1 回の探索が 24 時間でタイムアウトするとエラーになります |
| `--parallel N` | `1` | 並列エンジン数（1 以上） |
| `--multipv N` | `4` | 初回 MultiPV 数（1 以上） |
| `--multipv-delta CP` | `100` | 重複手を除いて K 行以上あり、残った評価値の最大値と最小値の差がこの値以内なら、上限まで K を増やして再探索する。`0` で無効（0 以上） |
| `--multipv-max N` | `16` | MultiPV 数の上限。合法手数も上限になる（--multipv 以上） |
| `--extend-ply N` | `0` | 展開した局面から最善手を N 手辿った局面も展開する |
| `--iterations N` | `1` | 周回数（1 以上） |
| `--max-new-positions N` | — | 累計追加局面数の上限（--extend-ply による追加分は超えることがある） |
| `--merge MODE` | `replace` | 逆伝播の合成。`replace` は伝播した値で置き換える（`min` は元の値と伝播した値の小さい方を使う） |
| `--work-dir PATH` | 必須 | 各周の成果物の保存先 |
| `--resume` | off | `--work-dir` の完了済みの周の続きから再開する |

```bash
cargo run -p tools --release --bin book_mine -- run \
  --book in.db \
  --out mined.db \
  --roots roots.txt \
  --side black \
  --engine /path/to/usi-engine \
  --engine-option "EvalFile=$SHOGI_DATA/nnue/model.bin" \
  --go "nodes 10000000" \
  --parallel 12 \
  --iterations 5 \
  --max-new-positions 20000 \
  --work-dir mine_work \
  --resume
```

### 周回ごとの出力

各周は次の順に処理し、成果物を `<work-dir>/iter-XXX/` に保存します。

| ファイル | 内容 |
|---|---|
| `leaves.txt`, `leaves.txt.entered`, `frontier.md` | その周の入力 book に対する `frontier` の出力 |
| `expanded.db`, `expand.md` | `expand` の出力 |
| `book.db`, `backprop.md` | `expanded.db` を逆伝播した book。次の周の入力になる |
| `summary.json` | 周の集計 (末端数・追加局面数・追加手数・値を埋めた手数) と実行設定。周の完了印として最後に書く |

逆伝播は `book_backprop` と同じ処理をライブラリとして呼びます (`--draw-value 0`、`--skip-unusable-moves`、`--skip-unsearched-children` 相当)。非合法手や `none` 行の値 (ラベル付けできず 0/0 のまま残った行を含む) が局面の best になって伝播しないよう、これらを best から除きます。また、候補手が 1 件以上あり全行の `depth=0` の未探索局面は、直接キー・反転キーとも子局面が book に無いものとして扱い、親の手の探索値を保持します。この逆伝播の判定には `value` を使わず、候補手の無い局面は除外しません。未探索の子の 0 が親の実探索値を上書きすることを防ぐためです。加えて、逆伝播入力時に全候補が `value=0 depth=0` の局面は行を保持し、次の frontier で未探索として列挙できるようにします。循環・連続王手・同値補正の扱いは `book_backprop` と同じです（[規則](book_backprop.md)）。探索 depth は保持し、合流手の自動補完は run では無効です。journal は `<work-dir>/journal.jsonl` に全周分を追記し、周をまたいで再利用します。エンジンは周をまたいで起動したままにします。

周回は次のいずれかで終わります。

- `--iterations` 周に達した
- 累計追加局面数が `--max-new-positions` に達した。各周の末端数は残り予算で打ち切ります (`--extend-ply` で辿った局面の分は超過しえます)
- 全ての非終端末端を処理し、局面・手の追加も値の埋め込みも無かったうえ、逆伝播後に再計算した frontier に既知の終端以外の末端が無い。`--max-leaves` や残り局面予算で打ち切った周は、追加ゼロでも収束としません

宣言勝ち・合法手なしと判明した末端は、ply を除き実際の先後を保持したキーで終端として `summary.json` の `terminal_keys` に記録し、探索設定が一致する間、以後の frontier 出力と件数制限の対象から除きます。Point27 は先手28点・後手27点なので宣言勝ちは反転局面に流用しません。合法手なしも記録形式を統一するため実局面キーを使います。`all_leaves_processed` に打ち切りの有無も保存するので、`--resume` 後も後続の末端へ進めます。宣言勝ちは設定が一致する journal からも復元します。この2項目のない既存 summary は未収束として再開し、終端を再判定します。単独の `frontier` コマンドは run の終端記録を読みません。

終了時に最終周の `book.db` を `--out` に書き出します。

### 中断した周からの再開

`--resume` を付けると、`iter-001` から連続する完了済み (`summary.json` と `book.db` がある) の周を飛ばし、最後の完了周の `book.db` から続けます。保存済み summary が収束または全末端処理済みを示していても、その book の frontier を既知の終端を除いて再計算し、空の場合だけ周回を省略します。保存時に収束と判定された循環の出口も、再計算で見つかれば探索します。中断した周は最初からやり直しますが、探索結果は journal から再利用します。`--resume` 無しで前回の周や journal が残っている `--work-dir` を指定するとエラーにします。

`summary.json` には `--book` / `--roots` の正準パスと SHA-256、frontier 設定 (`--side` / `--window` / `--opp-min-count` / `--own-eps` / `--max-ply` / `--max-depth` / `--max-leaves`)、`--merge` を記録します。`--resume` 時にこれらが完了済みの周の記録と異なる場合はエラーにします。パスは記録用で比較せず、ファイルは SHA-256 で照合します (同じ内容の book を別パスに置いても再開できます)。実行設定を記録していない旧形式の `summary.json` を含む `--work-dir` は再開できないため、新しい `--work-dir` で開始してください。探索設定 (`--go` / MultiPV 設定 / エンジンのバイナリ・オプション。`EnteringKingRule` を含む) は journal の再利用条件で照合します。同じ条件から作る `search_settings_fingerprint` を summary にも保存し、不一致ならその周の終端キーと収束判定を無視して stderr に通知します。完了済み book は保持し、残る末端を再計算して、不一致の journal を使わず探索し直します。新フィールドのない旧 summary は終端キーを持つ場合だけ不一致として扱います。再探索するには完了済み周数より大きい `--iterations` を指定してください。

中断した周のディレクトリには、書きかけの `book.db` などが残ることがあります (逆伝播の `book.db` は atomic 書き込みではありません)。周の完了は `summary.json` の有無で判定し、`--resume` はその周を最初からやり直して上書きするため、`summary.json` の無い周の成果物は使わないでください。

探索エラーで worker を止めるとき、他の worker で実行中の探索には `stop` を送らず、その探索の完了を待って結果を journal に回収してからエラー終了します。長い `--go` では終了までその分の時間がかかります。

## self-check

```bash
book_mine self-check
```

平手から 4 手までの全合法手 (不成を含む) を数え、既知の値と合えば `ok` を出して終了コード 0 で終わります。合わなければエラーを出して 0 以外で終わります。引数はなく、ファイルを読み書きしません。

配る前の機械で、その機械の CPU に無い命令で build した book_mine を見分けるために使います。動かすのは平手から 4 手までの指し手生成と、3 手までの着手・取り消しです。CPU に無い命令がこの検査の中で実行されれば、Linux では SIGILL、Windows では終了コード `0xC000001D` で終わります。検査で通らない経路 (他のサブコマンドや局面) の命令までは確かめません。

## パス検証

`frontier` は `--book` / `--roots` / `--out` / `<out>.entered` / `--report`、`expand` は `--book` / `--out` / `--leaves` / `--journal` / `--report`、`run` は `--book` / `--out` / `--roots` の全ペアで正準パスの一致を検査し、同じファイルを指す組があれば起動時にエラーにします（Windows では未作成部分も大小文字を区別せず、Unix では区別します）。`run` ではさらに `--book` / `--roots` / `--engine` / `--out` が `<work-dir>/journal.jsonl` や `<work-dir>/iter-*/` 以下（`summary.json` を含む）の内部成果物を指す場合も、未作成の出力先を含め起動時に拒否します。起動時に既存の journal と iter-* 以下を検査し、内部成果物の symlink／junction はリンク先によらず拒否します。各周の開始時にも検査します。book.db、expanded.db、summary.json、leaves、各 report を含むため、内部ファイルリンクから入力や宣言済み出力への書き込みも拒否します。実行中に別プロセスが内部成果物を差し替える操作には対応しません。

## 対応していない処理

- `frontier` で、伝播後に最善へ繰り上がった未展開の手を優先して列挙するモードなど、上記以外のモード。反駁の点検は `master audit --refutation-table / --enqueue-out` でできます
- 入玉局面のプレイアウトラベル (frontier の入玉フラグ出力まで)
- 同値で depth の異なる非 best 手を `value - 1` する補正

## `tree`: 台帳を共有する独立した木

木ごとに根と自分の側を決め、同じ局面の読みを台帳で共有します。[木を伸ばす規則](book_mine-internals.md#tree-台帳を共有する独立した木) を確認してから、次の順に進めます。既存の局面への合流だけで終わった追加読みの回数は状態の `settle_rounds_merged` に出ます。キューの行の `opts` で `settle_ignore_merged` を真にすると、その回を `settle_rounds` の上限に数えません。

### 常駐

1. [tree serve](book_mine-internals.md#常駐) でエンジンを起動します。`EvalFile` または `EvalDir` が要ります。
2. 別の端末で [tree enqueue](book_mine-internals.md#対象のキュー) を実行し、標準出力の受領を [tree wait](book_mine-internals.md#状態と待機) に渡します。
3. 終了した木の状態と `ready` を確かめます。[登録できる木](book_mine-internals.md#出力と登録可否) を [tree register](book_mine-internals.md#定跡の元データへの登録) で点検し、元データに反映するときだけ `--apply` を付けます。 根の手数が手番と偶奇で合わない木 (`node_moves.tsv` の `ply`) は、登録の段で止まります。

```bash
book_mine tree serve --state /path/to/state --out-root /path/to/trees \
  --engine /path/to/engine \
  --engine-option "EvalFile=$SHOGI_DATA/nnue/model.bin" \
  --engine-option "LS_PROGRESS_COEFF=$SHOGI_DATA/progress/coeff.json" \
  --engine-option DrawValueBlack=-70 --engine-option DrawValueWhite=70 \
  --nodes 1000000000 --multipv 3 --hash 1024 --workers 16
```

```bash
receipt=$(book_mine tree enqueue --state /path/to/state --id opening \
  --root "startpos moves 7g7f" --own w --depth 3)
book_mine tree wait --state /path/to/state --receipt "$receipt"
```

上限が 1 億ノードより大きい読みでは、途中の 1 億・3 億・5 億ノードなどでの上位の手も台帳に残ります ([読みの途中の上位の手](book_mine-internals.md#読みの途中の上位の手))。

木をすべて読み終えても `IDLE` の状態で受け付けを続けます。終了するには `<state>/stop` を作り、再開するときは取り除いて同じコマンドを実行します。

### 短い木を先に読む

木は `priority` の小さい順に、同じ `priority` では受け付けた順に読みます。長く伸ばす木を先に受け付けていると、
数局面で終わる木がその後ろで待ちます。`tree serve` に `--short-first <手数>` を付けると、同じ `priority` の中では、
伸ばし直しが無く (`settle_rounds` が 0)、`depth + extend` がその手数以下の木を先に読みます。
木の定義は変わらないので、再起動のときに付け外しできます。

動いている serve の手数を変えるには、`<state>/short-first` に整数を置きます。再起動は要りません。
書きかけの数を読ませないよう、同じ dir の別名に書いてから置き換えてください。
このファイルがある間は `--short-first` より優先し、消すと `--short-first` の値 (無ければ受付順) に戻ります。

```bash
echo 7 > /path/to/state/short-first.new && mv /path/to/state/short-first.new /path/to/state/short-first
```

[順の決め方](book_mine-internals.md#受け付けとチェックポイント)を参照してください。

### 複数台での局面予約

台帳を交換していても、別の台が読んでいる途中の局面はまだ台帳にありません。
各台で `BOOK_TREE_RESERVATIONS` に同じ予約サービスへの接続先を指定すると、
他の台が予約した局面を後回しにして、別の局面を先に読めます。

予約サービスは別途用意してください。未設定時や接続できない間は単独で読みます。
結果の共有には引き続き台帳の取り込みが必要です。
[接続方法と通信形式](book_mine-internals.md#複数の-serve-の探索予約)を参照してください。

### 木の操作を選ぶ

| コマンド | 目的 |
|---|---|
| [`tree serve`](book_mine-internals.md#常駐) | キューの対象を共有エンジンで読む |
| [`tree enqueue`](book_mine-internals.md#対象のキュー) | キューに対象を足す (検査してから追記し、受領を出す) |
| [`tree seeds`](book_mine-internals.md#tree-seeds-自己対局から次に読む根を作る) | 自己対局の棋譜から次に読む木のキューの行を作る |
| [`tree wait`](book_mine-internals.md#状態と待機) | 受領の範囲の対象が処理され、終わるまで待つ |
| [`tree status`](book_mine-internals.md#tree-status-複数の台の進みと-idle-までの時間) | 複数の台の進みと局面の増加を含む残り時間を表示する |
| [`tree queue-review`](book_mine-internals.md#tree-queue-review-台ごとの残りと未着手の木を点検する) | 受付と進みの写しから未着手の木を点検し、保留候補の行を書く |
| [`tree replay`](book_mine-internals.md#台帳からの再生) | 台帳だけから木を再生成する |
| [`tree estimate`](book_mine-internals.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) | 積む前の行を台帳だけで組み立て、台帳から組める局面と次に読む局面を数える |
| [`tree import-journal`](book_mine-internals.md#別の台帳の読みの取り込み) | 別の台帳の読みを元の条件のまま足す |
| [`tree lines`](book_mine-internals.md#tree-lines-延長線と実戦手の打ち切り理由) | 完了した木の延長線と実戦手の伝播が止まった理由を表示する |
| [`tree register`](book_mine-internals.md#定跡の元データへの登録) | ready の木の手を定跡の元データの表に登録する |
| [`tree inventory`](book_mine-internals.md#tree-inventory-登録していない読み終わった木の一覧) | 読み終わった木のうち、登録していない出力先を一覧にする |

### `tree status`: 複数の台の進みと idle までの時間

[実行例とオプション](book_mine-internals.md#tree-status-複数の台の進みと-idle-までの時間) を参照してください。台ごとの進みと、読み終えるまでの見込みを確認できます。

### `tree estimate`: 積む前に台帳から組める局面と次に読む局面を数える

[実行例とオプション](book_mine-internals.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) を参照してください。キューに足す前に、台帳だけで組める局面と新たに読む局面を数えます。

台帳の読みは局面キーを使ってメモリ上のハッシュ表から引きます。必要なメモリは、台帳にある局面の数と各局面に保持する読みの量に応じて増えます。表の拡張時も読み本体は複製しません。複数の木をまとめて渡すと、同じ索引を共有できます。

循環を含む木では、同じ局面でも、そこまでに通った局面によって引き分けになる手が変わります。評価値を伝播するときは局面を番号で辿り、同じ手順上の局面に戻る手には、循環を閉じた側の引き分け値を使います。局面ごとの作業領域は木の大きさに応じて確保し、手順を切り替えても再利用します。

木ごとに優先する読みが決まっている場合は、`--fingerprints-by-tree FILE` に木の id と本読みの指紋を対応させた JSON オブジェクトを渡します。台帳を一度だけ読み、各木で指定の条件の読みを優先します。入力の途中で指紋のない木に当たると、それまでの出力を残してエラーで終了します。条件を比較する場合は `--fingerprint` を繰り返します。

#### `--snapshot-root`: 組めた所までの木と main を書く

[tree estimate で木の写しを保存する手順](book_mine-internals.md#--snapshot-root-組めた所までの木と-main-を書く) を参照してください。
`--partial-registration` 付きでは、各木の `registration_status.json` に次に読む局面の数 `missing` とその局面のキーの一覧 `missing_positions` も書きます。読み中の木がどの局面を読んでいるかを外から調べるときに使います。

同じ木を繰り返し見積もるときは、`--memo-dir DIR` に毎回同じ専用ディレクトリを指定すると、入力が変わらない判定を再利用できます。`--snapshot-root` の外に置いてください。写しと標準出力の内容は変わりません。

`--partial-registration` と併用すると、同じディレクトリの `.journal-validation` に台帳の行ごとの検査結果も保存します。内容と除外指定が一致する範囲だけを再利用し、追記分との競合や採用する読みは毎回判定します。キャッシュは自分で作成したものだけを使い、不要になったら専用ディレクトリごと削除できます。

さらに `--snapshot-root` と読み条件の指紋を指定すると、`<DIR>/<id>/<own>/<指紋>.snapshot` に写しも保存します。同じ実行ファイルで木の定義と参照局面の読みが一致する場合に再利用します。未読だった局面に読みが入ると、そこを参照した木を組み直します。

#### 写しの登録可否と台帳の範囲

[部分登録に使う台帳の範囲と登録条件](book_mine-internals.md#写しの登録可否と台帳の範囲) を参照してください。

### `tree lines`: 延長線と実戦手の打ち切り理由

[実行例とオプション](book_mine-internals.md#tree-lines-延長線と実戦手の打ち切り理由) を参照してください。完了した木の最善手順と、延長線や実戦の手順が止まった理由を TSV で確認できます。

## 元データの管理

元データは 13 列の TSV です。まず `book_mine master validate --master moves.tsv` で書式と合法手を確かめます。次に `master audit` で伝播後の値を点検し、`master export` で書き出した定跡とプリセットを `master check` で検査します。

| 目的 | コマンド |
|---|---|
| 手を追加する | [`add`](book_mine-internals.md#master-add-元データへの行の追加と置換)・[`add-reads`](book_mine-internals.md#master-add-reads-読みから追加候補を作る)・[`hold-early`](book_mine-internals.md#master-hold-early-序盤の-main-の替わりを保留に戻す) |
| 版を作り、差を調べる | [`validate`](book_mine-internals.md#master-validate-元データの全件検査)・[`audit`](book_mine-internals.md#master-audit-定跡の元データの点検)・[`export`](book_mine-internals.md#master-export-定跡プリセット注釈の書き出し)・[`check`](book_mine-internals.md#master-check-書き出した定跡とプリセットの検査)・[`main-changes`](book_mine-internals.md#master-main-changes-元データの-main-の変更)・[`diff`](book_mine-internals.md#master-diff-2-つの定跡の差分) |
| 読みを足す局面を探す | [`walk`](book_mine-internals.md#master-walk-自分が読み始める局面と重み)・[`exits`](book_mine-internals.md#master-exits-元データを辿って出口を列挙する)・[`exit-report`](book_mine-internals.md#master-exit-report-版ごとの出口の報告)・[`main-line`](book_mine-internals.md#master-main-line-main-対-main-で定跡が切れる所)・[`one-way`](book_mine-internals.md#master-one-way-台帳から一本道の区間を探す)・[`close-alternatives`](book_mine-internals.md#master-close-alternatives-木の-main-に値が近い候補手を探す)・[`rejoin`](book_mine-internals.md#master-rejoin-相手の手で定跡に戻ると値が下がる局面)・[`cycles`](book_mine-internals.md#master-cycles-先手の千日手の循環を塞ぐ手) |
| 別の定跡や読みと比べる | [`compare`](book_mine-internals.md#master-compare-自前の定跡と外部定跡の突き合わせ)・[`opp-book-diff`](book_mine-internals.md#master-opp-book-diff-外部定跡と食い違う局面)・[`opening-report`](book_mine-internals.md#master-opening-report-戦型の候補を比べる表)・[`cross-read`](book_mine-internals.md#master-cross-read-別のエンジンで読んで-main-の値と割れる局面を出す) |
| 対局を調べる | [`game-gaps`](book_mine-internals.md#master-game-gaps-対局の手順と元データの抜け)・[`game-pave`](book_mine-internals.md#master-game-pave-負けた局の崩れまでを定跡につなぐ)・[`game-reads`](book_mine-internals.md#master-game-reads-対局で長く読んだ手を条件つきの読みに変換する)・[`exit-drift`](book_mine-internals.md#master-exit-drift-定跡を出たときの値とその後の評価値勝敗) |
| 手順を共有する | [`line-db`](book_mine-internals.md#master-line-db-注目の線を辿る定跡)・[`kif-tree`](book_mine-internals.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す)・[`slice`](book_mine-internals.md#master-slice-で注目の線を-json-に書き出す)・[`app-import`](book_mine-internals.md#master-app-import-で研究ノートの読みを取り込む) |

### `master validate`: 元データの全件検査

13 列の TSV を変更せず、書式と合法手を検査します。誤りは入力の行番号順に確認できます。手数 (`ply`) と手番の偶奇は検査しません (新しく入る行は `tree register`・`borrow value`・`master add` で検査します)。 [実行例とオプション](book_mine-internals.md#master-validate-元データの全件検査)

### `master add`: 元データへの行の追加と置換

追加表を読み込むか、平手からの手順を指定します。置換する場合は、書き込む前に対象の行を確かめます。書き込む行の空でない手数 (`ply`) が 1 以上で手番と偶奇が合わなければ止まります (先手番は奇数、後手番は偶数)。 [実行例とオプション](book_mine-internals.md#master-add-元データへの行の追加と置換)

### `master hold-early`: 序盤の main の替わりを保留に戻す

序盤で main が替わった局面を、応手が何手続くかで分類します。保留した枝の途切れを次に読む木の根にできます。 [実行例とオプション](book_mine-internals.md#master-hold-early-序盤の-main-の替わりを保留に戻す)

### `master add-reads`: 読みから追加候補を作る

読みのログから追加候補を作り、各手と 1 位の差の平均で main・alt・bench を決めます。 [実行例とオプション](book_mine-internals.md#master-add-reads-読みから追加候補を作る)

### `master one-way`: 台帳から一本道の区間を探す

上位 2 手の差が大きい局面が何手続くかを台帳で調べます。 [実行例とオプション](book_mine-internals.md#master-one-way-台帳から一本道の区間を探す)

### `master export`: 定跡・プリセット・注釈の書き出し

対局用の定跡とプリセット、手の出所や読みを確かめるための注釈を書き出します。 [実行例とオプション](book_mine-internals.md#master-export-定跡プリセット注釈の書き出し)

### `master close-alternatives`: 木の main に値が近い候補手を探す

木の main と値が近く、まだ先を読んでいない手を探して再探索のキューを作ります。 [実行例とオプション](book_mine-internals.md#master-close-alternatives-木の-main-に値が近い候補手を探す)

### `master main-changes`: 元データの main の変更

2 つの元データを比較し、main が替わった局面への手順や応手の続き方を調べます。 [実行例とオプション](book_mine-internals.md#master-main-changes-元データの-main-の変更)

### `master diff`: 2 つの定跡の差分

2 つの `.db` で局面の増減と手の並びを比較します。評価値や深さだけの違いは出ません。 [実行例とオプション](book_mine-internals.md#master-diff-2-つの定跡の差分)

### `master check`: 書き出した定跡とプリセットの検査

書き出した定跡とプリセットの整合性、到達できる局面、循環への入口を検査します。 [実行例とオプション](book_mine-internals.md#master-check-書き出した定跡とプリセットの検査)

### `master audit`: 定跡の元データの点検

読みの値を逆伝播して、いまの main より良い手がある局面を探します。まず変更候補を確認し、保存するときだけ `--apply` を付けます。 [実行例とオプション](book_mine-internals.md#master-audit-定跡の元データの点検)

#### 両方の手番を 1 つのグラフで解く

[master audit で両方の手番に控えや合流手を加える方法](book_mine-internals.md#両方の手番を-1-つのグラフで解く) を参照してください。

#### 相手の合流手

[master audit で相手の合法手から合流を調べる方法](book_mine-internals.md#相手の合流手) を参照してください。

### `master rejoin`: 相手の手で定跡に戻ると値が下がる局面

相手が定跡に無い手を指して定跡に戻ったときに、期待した値を下回る局面を調べます。 [実行例とオプション](book_mine-internals.md#master-rejoin-相手の手で定跡に戻ると値が下がる局面)

### `master cycles`: 先手の千日手の循環を塞ぐ手

相手の合法手で定跡に戻る循環を探し、自分のどの手を外せば塞げるかを調べます。 [実行例とオプション](book_mine-internals.md#master-cycles-先手の千日手の循環を塞ぐ手)

### `master walk`: 自分が読み始める局面と重み

自分は main を指し、相手は対局でよく指される手や外部定跡の手を選ぶと仮定します。読み始める局面を到達しやすさで比べられます。 [実行例とオプション](book_mine-internals.md#master-walk-自分が読み始める局面と重み)

### `master exits`: 元データを辿って出口を列挙する

自分は main、相手は main・alt を指して着く出口を分類し、次に読む木を選びます。 [実行例とオプション](book_mine-internals.md#master-exits-元データを辿って出口を列挙する)

### `master game-gaps`: 対局の手順と元データの抜け

対局の手順と元データを照合し、登録されていない手を探します。 [実行例とオプション](book_mine-internals.md#master-game-gaps-対局の手順と元データの抜け)

### `master game-pave`: 負けた局の崩れまでを定跡につなぐ

負けた局で形勢が崩れるまでの手をつなぎ、伝播後の値と照合します。 [実行例とオプション](book_mine-internals.md#master-game-pave-負けた局の崩れまでを定跡につなぐ)

### `master exit-drift`: 定跡を出たときの値と、その後の評価値・勝敗

定跡を出たときの値とその後の評価値・勝敗を局ごとに並べ、版ごとに集計します。 [実行例とオプション](book_mine-internals.md#master-exit-drift-定跡を出たときの値とその後の評価値勝敗)

### `master game-exits`: 他者の対局を main の線に当てた出口

他者の対局を、自分の側だけ main を指し続けた線として元データに当て、自分の手番で main の無い局面 (出口) ごとに局数・自分の側の勝ち・引き分け・負けの局数・定跡の値・対局者の評価値を並べます。勝敗の向きが定跡の値と逆になった局は、局ごとの出口の手数を付けて挙げます。出口の後に相手が即指しを長く続けた局 (相手の定跡が先まで続く局。一度考えてから定跡に合流した分もつなぐ) と、出口の局面の評価値が自分の側に良い局も挙げます。 [実行例とオプション](book_mine-internals.md#master-game-exits-他者の対局を-main-の線に当てた出口)

### `master game-reads`: 対局で長く読んだ手を条件つきの読みに変換する

対局で長く読んだ手を、時間で探索を止めた条件とともに台帳の行に変換します。 [実行例とオプション](book_mine-internals.md#master-game-reads-対局で長く読んだ手を条件つきの読みに変換する)

### `master main-line`: main 対 main で定跡が切れる所

両者が main を指すと定跡がどこで切れるかを調べます。同じ局面に戻ったときは、先手の打開手を選んでその手を読む木の行を書き出せます。手順は評価値つきの KIF にできます。 [実行例とオプション](book_mine-internals.md#master-main-line-main-対-main-で定跡が切れる所)

### `master cross-read`: 別のエンジンで読んで main の値と割れる局面を出す

別のエンジンで定跡の局面を読み、main と値が大きく違う局面を木の根の候補にします。 [実行例とオプション](book_mine-internals.md#master-cross-read-別のエンジンで読んで-main-の値と割れる局面を出す)

### `master exit-report`: 版ごとの出口の報告

定跡の出口を分類し、すでに受け付けた木と照らし合わせて次に読む木を選びます。 [実行例とオプション](book_mine-internals.md#master-exit-report-版ごとの出口の報告)

### `master opening-report`: 戦型の候補を比べる表

戦型ごとに自分の手を替え、出口の値、対局の実績、危ない局面を通る重みを比べます。 [実行例とオプション](book_mine-internals.md#master-opening-report-戦型の候補を比べる表)

### `master compare`: 自前の定跡と外部定跡の突き合わせ

自前の main と外部定跡の手で進め、出口とその値、対局の実績を比べます。 [実行例とオプション](book_mine-internals.md#master-compare-自前の定跡と外部定跡の突き合わせ)

### `master opp-book-diff`: 外部定跡と食い違う局面

自分の手番で main の伝播値と外部定跡の値が食い違う局面を探します。 [実行例とオプション](book_mine-internals.md#master-opp-book-diff-外部定跡と食い違う局面)

## `borrow`: 大きい定跡の木を借りる

1. [borrow cut](book_mine-internals.md#切り出し) で外部定跡（`.db` または `.ybb`）から木を切り出します。
2. [出口を読む手順](book_mine-internals.md#読み) に従い、キューを `tree enqueue` で渡します。
3. [borrow value](book_mine-internals.md#値付けと登録) で自分の読みを伝播し、登録する手を確かめます。

### `master line-db`: 注目の線を辿る定跡

注目する手順の元データに読み終えた木を合わせ、伝播後の値を付けてビュアー用に書き出します。 [実行例とオプション](book_mine-internals.md#master-line-db-注目の線を辿る定跡)

### `master kif-tree` で出口を絞った変化つき KIF を書き出す

出口の値が条件を満たす手順だけを定跡から選び、変化つきの UTF-8 KIF にします。 [実行例とオプション](book_mine-internals.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す)

### `master slice` で注目の線を JSON に書き出す

研究ノートで調べる手順と候補手を、値や出所と一緒に JSON に切り出します。 [実行例とオプション](book_mine-internals.md#master-slice-で注目の線を-json-に書き出す)

### `master app-import` で研究ノートの読みを取り込む

研究ノートが書き出した JSON をアプリ専用の台帳と登録用の木に変換します。 [実行例とオプション](book_mine-internals.md#master-app-import-で研究ノートの読みを取り込む)

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| 入力と出力が重なると表示される | [パス検証](#パス検証) に挙げたファイルを別々の場所に置く |
| エンジンが MultiPV を持たない | expand・run で `--multipv 1 --multipv-delta 0` を指定する |
| 再開しても探索が始まらない | 完了した周の数と `--iterations`、追加局面数の上限を確認する |
| 木の受付が進まない | [状態と待機](book_mine-internals.md#状態と待機) の `queue_error` と [並列数・停止・監視](book_mine-internals.md#並列数停止監視) の `ALERT` を見る |

## 関連資料

- [book_backprop で定跡の値を逆伝播する](book_backprop.md)
- [tree・master・borrow の全オプションと入出力](book_mine-internals.md)
