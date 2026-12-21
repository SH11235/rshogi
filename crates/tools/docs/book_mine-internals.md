# book_mine — 木の探索・元データの管理・外部定跡の利用

[本編のクイックスタート](book_mine.md#クイックスタート) では、1 つの定跡を展開する手順を説明します。ここでは、木を台帳で共有するときと、元データから定跡を作るときの指定方法を説明します。

**tree**　[serve](#常駐) ・ [enqueue](#対象のキュー) ・ [seeds](#tree-seeds-自己対局から次に読む根を作る) ・ [wait](#状態と待機) ・ [status](#tree-status-複数の台の進みと-idle-までの時間) ・ [queue-review](#tree-queue-review-台ごとの残りと未着手の木を点検する) ・ [replay](#台帳からの再生) ・ [estimate](#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) ・ [import-journal](#別の台帳の読みの取り込み) ・ [lines](#tree-lines-延長線と実戦手の打ち切り理由) ・ [register](#定跡の元データへの登録) ・ [inventory](#tree-inventory-登録していない読み終わった木の一覧)

**master**　[validate](#master-validate-元データの全件検査) ・ [add](#master-add-元データへの行の追加と置換) ・ [hold-early](#master-hold-early-序盤の-main-の替わりを保留に戻す) ・ [add-reads](#master-add-reads-読みから追加候補を作る) ・ [one-way](#master-one-way-台帳から一本道の区間を探す) ・ [export](#master-export-定跡プリセット注釈の書き出し) ・ [close-alternatives](#master-close-alternatives-木の-main-に値が近い候補手を探す) ・ [main-changes](#master-main-changes-元データの-main-の変更) ・ [diff](#master-diff-2-つの定跡の差分) ・ [check](#master-check-書き出した定跡とプリセットの検査) ・ [audit](#master-audit-定跡の元データの点検) ・ [rejoin](#master-rejoin-相手の手で定跡に戻ると値が下がる局面) ・ [cycles](#master-cycles-先手の千日手の循環を塞ぐ手) ・ [walk](#master-walk-自分が読み始める局面と重み) ・ [exits](#master-exits-元データを辿って出口を列挙する) ・ [game-gaps](#master-game-gaps-対局の手順と元データの抜け) ・ [game-pave](#master-game-pave-負けた局の崩れまでを定跡につなぐ) ・ [exit-drift](#master-exit-drift-定跡を出たときの値とその後の評価値勝敗) ・ [game-exits](#master-game-exits-他者の対局を-main-の線に当てた出口) ・ [game-reads](#master-game-reads-対局で長く読んだ手を条件つきの読みに変換する) ・ [main-line](#master-main-line-main-対-main-で定跡が切れる所) ・ [cross-read](#master-cross-read-別のエンジンで読んで-main-の値と割れる局面を出す) ・ [exit-report](#master-exit-report-版ごとの出口の報告) ・ [opening-report](#master-opening-report-戦型の候補を比べる表) ・ [compare](#master-compare-自前の定跡と外部定跡の突き合わせ) ・ [opp-book-diff](#master-opp-book-diff-外部定跡と食い違う局面) ・ [line-db](#master-line-db-注目の線を辿る定跡) ・ [kif-tree](#master-kif-tree-で出口を絞った変化つき-kif-を書き出す) ・ [slice](#master-slice-で注目の線を-json-に書き出す) ・ [app-import](#master-app-import-で研究ノートの読みを取り込む)

**borrow**　[cut](#切り出し) ・ [value](#値付けと登録)

## `tree`: 台帳を共有する独立した木

`tree` は `frontier / expand / run` と別の展開規則です。根の読みの候補と実戦の手順から始め、こちらの手番は1位、相手の手番は上位 `opp_n` 手を伸ばします。根以外で1位の絶対値が `stop` 以上なら規則と実戦の枝を止めます。未展開手が伝播後の展開手を上回ると、回の終わりに FORCE に加えて最大 `rounds` 回伸ばし直します。根は STOP を無視し、こちらの根の候補が1手だけなら2位も加えます。

`stop_run` (1〜10、既定 1) を 2 以上にすると、1 位の値 の絶対値が `stop` 以上の局面が同じ符号 (先手良し・後手良し) で `stop_run` 局面続いたところで止めます。数え始めは根で、根も1局面として数えます。符号が替わるか、`stop` に届かない局面を挟むと数え直します。唯一手の局面と、短い読みで飛ばした局面、宣言勝ちの局面は、値が無いので連続を切ります。木の中で複数の親から合流する局面は、合流元のすべての親で連続が足りるときだけ止めます。読む順や再開に関係なく同じ木になります。`stop_run = 1` では `stop` 以上の最初の局面で止めます。

合法手が唯一の局面はエンジンで読まず、その手を必ず伸ばして子の伝播値を使います。`depth`・`depth + extend`・STOP・伸ばし直しの上限に達していても同じで、唯一手が連続すればその先まで辿ります。合法手 0・宣言勝ち・循環には唯一手の規則を適用しません。宣言できる可能性のある局面と、唯一手の先に合法手がない局面はエンジンに判定を委ねます。既存の台帳に唯一手の読みがあっても使わないため、同じ台帳の `replay` でも唯一手の先まで木が伸び、値が変わることがあります。先の読みが台帳に無ければ追加の読みが必要です。

唯一手を含む木の出力は、`forced_move` を読める `book_mine` で開いてください。

唯一手の接続は台帳には書かず、読み条件の指紋にも含めません。木の `d<段>.jsonl` には `forced_move` を持つ構造行として残し、`multipv` は空、`nodes_limit` は 0、読み時間の `sec` は省略し、実測 `nodes` は null とします。`node_moves.tsv`・`own_nodes.tsv` と `tree.db` にはその辺と子からの値を残し、登録時の `evals` は伝播値、`value_kind` は通常の `tree:K` の規則です。`report.txt`・serve・inventory の読み件数には構造行を数えません。queue-review の所要時間は実際の読み件数に基づく見込みで、未着手の木の唯一手の数を事前には予測しません。

`tree serve --skip-gap 500` を付けると、本読みがまだ無い根以外の局面を、同じエンジン・option の短い読み (`--skip-nodes`、既定 1000000、MultiPV 2 固定) で先に調べます。既定は無効です。省略設定は受付時の木の定義に保存し、再開時は保存値を使います。起動引数の変更は新規受付に適用されるため、既存の木の設定を替える場合は再度 enqueue してください。唯一手を先に処理し、宣言勝ちの可能性のある局面は省きません。2 手の値が詰みの値域でなく、1 位 − 2 位が指定差以上、かつ 1 位の絶対値が `stop` 未満のときだけ本読みを省きます。`stop` と等しい値は本読みへ進みます。段 0・延長なしの束 (borrow を含む) には短い読みを入れません。

本読みは指定条件を優先し、無ければ他条件の本読みを再利用します (`require_condition:true` は完全一致のみ)。短い読みは通常の engine 台帳行に専用の `tag=serve:shallow` を付け、詰み値を含む場合は `serve:shallow:mate` とします。短い読みの条件には `shallow:true` も記録して指紋に含めるため、ノード数・MultiPV・エンジン・option が同じ本読みとも区別できます。本読みの条件と指紋は変わりません。台帳を読み込むとき、条件の `shallow` と専用タグが食い違う行は不正行として除外します。`shallow` のない旧形式の短い読みもこの対象で、必要に応じて読み直します。この印の行は本読みの選択・登録時の指紋照合・export・`master one-way` には使いません。import は印を保って取り込み、省略判定だけが条件一致の短い読みを取得します。印のない旧行の選択規則は変わりません。詰みの印と既存の詰み値域 (絶対値が `30000 − MAX_PLY` 以上) は省略判定から除きます。

省いた局面は `skipped` 構造行に短い読みの 2 手・値・差を記録します。候補は 1 位の手だけで、通常区間では `game` の手も子に加えます。延長区間では `game` を自動追加しませんが、伸ばし直し (settle) が明示した FORCE の手は追加します。選んだ手の伝播値が短い読みの 2 位を下回れば省略を取り消し、本読みを求めます。段数・延長・STOP・伸ばし直しの上限を越えて子を伸ばし、局面と辺には子の伝播値を使います。出力・登録・読み件数は唯一手の構造行と同じ扱い (`tree:K`) です。短い読みの実測時間は台帳に残り、serve の秒数／ノードと `tree status` の速度集計からは除外します。省略は局面を取り込んだ時点の台帳で決めます。本読みが入った省略局面は、次の木の展開・再生時に通常の局面として扱います。

省略を再現する `tree replay` の TOML には `skip = { gap = 500, nodes = 1000000 }` と本読みの `fingerprint` (または CLI の `--fingerprint`) を指定します。出力先に `skipped` 行があるのに定義に `skip` がなければ停止します。`skipped` の構造行は旧版では読めません。テスト用 simulation は確定した構造を再生し、構造行の読み時間・件数を数えません (短い読みの追加費用を予測するものではありません)。

通常の展開は `depth` 段までです。`extend` (既定 0) を指定すると、`depth` 段から `depth + extend` 段の手前までは、手番によらず読みの1位だけを伸ばします。根以外では `stop` と `stop_run` の条件を満たした局面で止まり、唯一手と本読みを省いた局面（`skipped`）の延長を除き `depth + extend` 段で止まります。延長区間でも、伸ばしていない手の生の値が伸ばした手の伝播後の値を上回ると、両手番で FORCE による伸ばし直しを行います。通常区間の伸ばし直しは `rounds` 回、延長区間は `extend_rounds` 回 (0〜10、既定 1) までです。同じ回に両区間の未解決手が出たら両方を伸ばし、それぞれの上限を超える区間には FORCE を足しません。延長 E 段で1回の伸ばし直しは最悪およそ (MultiPV−1)×E²/2 局面を読みます。回の数は通常区間と共有するので、通常区間の後の回の伸ばし直しで新しくできた延長区間の線は、`extend_rounds` を使い切っていれば伸ばし直されません。`extend` が 0 の木では `extend_rounds` は既定の 1 として扱います。追加した手の先も延長区間の1位・STOP・段数上限の規則で辿ります。`game`・`extra` は延長区間では使いません。回数を使い切った未解決手は `registration_status.json` の `unresolved` に残しますが、延長は補助的な読みなので、延長区間だけに残っている場合は NOT_READY にしません。通常区間に未解決手が残れば NOT_READY です。`depth = 0` でも延長でき、根では STOP を無視して1位だけを伸ばします。

`settle_rounds` (0〜499、既定 0) を指定すると、通常の展開・伸ばし直しが終わってから、根の伝播後の最善手、根の比較候補 (`extra` を含む)、木に局面がある実戦の各手から伝播後の最善手順を辿ります。祖先への循環は木と同じ千日手の値で評価します。STOP・詰み・合法手なし・宣言勝ち・循環・`depth + extend` の上限に達さず、未展開の手で止まった線だけを FORCE で伸ばし、その子から読みの1位を STOP・上限・合流まで辿ります。STOP を無視するのは根だけです。追加後に再び伝播して辿り、未展開の終端がなくなるか指定回数で終了します。`rounds`・`extend_rounds` は消費しません。

合流のない単一路では、1 回の settle が追加する局面数は線ごとに最大 `depth + extend − 終端の段` です。実戦手の線は各回に 1 手ずつ FORCE で延長区間へ進むため、辿る線数が増え、線ごとの総量はおおむね「回数 × extend」になります。ただし FORCE の子が既に深い段にある場合は、その部分木を浅い段へ付け直します。この浅い再発見で、それまで上限に達していた複数の葉が再び延長されることがあるため、先の式は追加局面数の厳密な上限ではありません。合流と台帳の既存の読みは再利用します。serve は追加局面も通常の work item として並列に読み、再起動時は受付済み定義と台帳から同じ回を再構築します。回数が正の場合だけ `registration_status.json` に `settle_rounds_used` と `unsettled` (開始局面・開始手・終端局面・未展開手・理由) を記録します。`unsettled` 自体や settle で新しく生じた不足は NOT_READY の理由にせず、通常の伸ばし直しで残った登録条件は維持します。0 のときは追加の読みを行わず、出力・状態を変えません。

settle 開始後は prefetch と speculation を停止し、追加局面は通常の work item として読みます。`settle_rounds` を知らない古い serve は、この欄を含む queue 行を拒否し、`settle_rounds > 0` を保存した state はチェックポイント全体を読み込めません。

木ごとの LEVEL は最短の段を回をまたいで保持し、浅い再発見は既存の辺の子孫にも伝えます。EDGE・RULE・FORCE は累積です。手数は根の手数に経路の長さを足した最小値を使います。台帳に他の木の読みがあっても、自分で要求した局面だけを評価します。negamax は各局面を空の祖先手順から評価し、その手順内の循環だけ `draw` にします。循環に入らない局面の値は手順に依らないので 1 度だけ計算します。大きな循環が重なる木で、循環の中を手順ごとに数える呼び出しが 1 回の評価で 200 万回を超えたら、以後は循環の中の局面も最初に求めた値を使い回します (別の手順から来たときの千日手の判定を引き継がない近似)。循環に入る手を指す側が先手なら `draw_black`、後手なら `draw_white` を (指定があれば) 使います (どちらもその手を指す側から見た値)。エンジンの `DrawValueBlack` / `DrawValueWhite` は、読む側 (根の手番) から見た千日手の値で、探索の中では相手側にはその符号を返した値になります。木をエンジンに合わせるなら、自分 (`own`) が先手の木は `draw_black = DrawValueBlack`・`draw_white = −DrawValueBlack`、後手の木は `draw_white = DrawValueWhite`・`draw_black = −DrawValueWhite` にします (−70 / 70 の組はどちらの条件も満たす)。`draw` 1 つだけでは、自分の側を正しくすると相手の側が逆向きになります。評価集合内の子に向かう MultiPV ∪ EDGE の手をつなぎます。同値は MultiPV の順、次に手の文字列順で選びます。

### 常駐

**`tree serve` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--skip-gap CP` | — | 短い読みの上位 2 手の差がこの値以上なら本読みを省く（0 以上） |
| `--skip-nodes N` | `1000000` | `--skip-gap` で使う短い読みのノード数（1 以上） |
| `--accept-fingerprint FP` | — | 互換用に受け付ける非推奨の指定。動作には影響しない（繰り返し可） |
| `--state PATH` | 必須 | 受付と進みを保存するディレクトリ |
| `--journal PATH` | `<state>/journal.jsonl` | 読みの台帳（JSON Lines） |
| `--imported-journal PATH` | — | `<state>/import/` から取り込んだ行の追記先。省略時は `--journal` に追記する |
| `--engine PATH` | 必須 | USI エンジンの実行ファイル |
| `--engine-option Name=Value` | — | `EvalFile` または `EvalDir` が必須。繰り返し可。[共通の指定規則](#エンジンオプションの指定規則)を参照 |
| `--nodes N` | 必須 | 1 局面の探索ノード数（1 以上） |
| `--multipv N` | `3` | 読む候補手の数（1 以上） |
| `--hash N` | `1024` | エンジン 1 プロセスの USI_Hash（MB、1 以上） |
| `--threads N` | `1` | worker で起動するエンジン 1 プロセスあたりの探索スレッド数 (1 以上) |
| `--workers N` | `16` | 並列に動かすエンジン数。既存の workers ファイルを優先 |
| `--stall-secs N` | `600` | 探索の nodes と depth が増えなくなってから ALERT を出すまでの秒数（1 以上） |
| `--prefetch` | off | 先読みを有効にする |
| `--prefetch-workers N` | — | 先読みだけを求められている読みかけの上限。現在の workers を超えない（省略時は現在の workers） |
| `--prefetch-preempt-below X` | `0.25` | 本来の要求に worker を譲る進みの境界。0〜1、境界以上は止めない |
| `--prefetch-work N` | `500000` | 影 1 本の計算量の上限。周回全体の単位の合計もこの値までなので、作り直すのは通常 1 周回に 1 本 (最大 4 本) |
| `--speculate-at X` | — | 本読みで観測ノード数が `ceil(ノード数の上限 × X)` 以上になり、MultiPV の組が揃うと上位の手の子を先読み候補にする（`--prefetch` が必要。0 より大きく 1 未満、例 `0.25`） |
| `--speculate-priority N` | — | priority が N 以下の木の子を優先して先読みする。元の木より priority が大きい木の本来の読みには、配分順で優先し、横取りもされない。priority が同じか小さい本来の読みには通常の横取り規則を適用する（`--speculate-at` が必要） |
| `--max-restarts N` | `3` | エンジンを再起動する回数の上限 |
| `--out-root PATH` | 必須 | 対象の出力の根。`<out-root>/<id>/<own>/g<世代>/` に書く。state に固定される |
| `--opp-n N` | `2` | キューの行で opts.opp_n を省いたときの既定（1〜8） |
| `--stop CP` | `300` | キューの行で opts.stop を省いたときの既定（1〜30000） |
| `--stop-run N` | `1` | キューの行で opts.stop_run を省いたときの既定（1〜10） |
| `--rounds N` | `3` | キューの行で opts.rounds を省いたときの既定（0〜10） |
| `--extend N` | `0` | キューの行で opts.extend を省いたときの既定（0〜200） |
| `--extend-rounds N` | `1` | キューの行で opts.extend_rounds を省いたときの既定（0〜10） |
| `--settle-rounds N` | `0` | キューの行で opts.settle_rounds を省いたときの既定（0〜499） |
| `--draw CP` | `0` | キューの行で opts.draw を省いたときの既定（−30000〜30000） |
| `--trace-dir PATH` | — | 読みごとに探索の途中の info 行を `<trace-dir>/<起動の id>.jsonl` に追記する。state に固定されず、起動ごとに付け外しできる |
| `--pending-secs SECS` | — | 木ごとの「要るのにまだ読みが無い局面」を、この秒数ごとに `<state>/pending.jsonl` に書き出す（1 以上） |

起動時は台帳と取り込み台帳の行を一定量ずつ並列に解析・検査して、台帳順に索引へ登録します。木の初回展開は全部の木を並列に展開し、出力・失敗・未読局面の要求を受付順に反映します。初回展開と反映が終わったら、起動専用のスレッドプールを破棄してから探索 worker を生成します。

起動専用のスレッドプールの上限は、正の整数で指定した `RAYON_NUM_THREADS` の値です。有効な指定がなければ、利用可能な論理 CPU 数と 16 の小さい方を使います。`RAYON_NUM_THREADS=1` のときと、プールを作れなかった場合 (標準エラーに 1 行出す) は、木を 1 本ずつ展開して結果を反映します (展開済みの木を溜めないので、起動時のメモリを抑えたいときに使えます)。各台帳の読み込みや木の復元などにかかった秒数を標準エラーへ `serve startup stage=... sec=...` の形式で出します。木の初回展開と反映は合わせて `advance_and_apply_trees` として記録します。

```bash
book_mine tree serve --state /path/to/state --out-root /path/to/trees \
  --engine /path/to/engine \
  --engine-option "EvalFile=$SHOGI_DATA/nnue/model.bin" \
  --engine-option "LS_PROGRESS_COEFF=$SHOGI_DATA/progress/coeff.json" \
  --engine-option DrawValueBlack=-70 --engine-option DrawValueWhite=70 \
  --nodes 1000000000 --multipv 3 --hash 1024 --workers 16
```

#### エンジンオプションの指定規則

`tree serve` と `tree import-journal` では、`--engine-option Name=Value` に次の規則が適用されます。

- モデルは `EvalFile` または `EvalDir` の正式な綴りで明示してください。既定のモデルは推測しません。
- オプション名の前後の空白と ASCII の大文字・小文字の違いを無視して、同じ名前を複数回指定するとエラーになります。
- `Threads`・`USI_Hash`・`MultiPV` を併記する場合は、この綴りで指定してください。値は前後の空白を除いた後、それぞれ `--threads`・`--hash`・`--multipv` の値の十進表記と文字列として一致する必要があります。例えば、`--threads 1` に対して `Threads=01` はエラーになります。

serve では指定した全 option が engine から広告されることも確認します。読み条件と参照ファイルは実行中に変更しないでください。`Threads` と `USI_Hash` は、起動時にそれぞれ `--threads` と `--hash` の値を設定します。MultiPV と nodes は木ごとの `opts` を使い、省略時は `--multipv` / `--nodes` を使います。局面ごとに `usinewgame` と `isready` を送り、手順履歴を渡さず `position sfen` と `go nodes` で読みます。bound 付き info は捨て、MultiPV 番号ごとの最後の行を番号順に保存します。値の順序は詰め直しません。受理する読みの中で手が重複した場合は検査エラーにします。mate は符号付き `30000 - |n|` です。

スレッド数は読み条件の指紋に含まれます。スレッド数が 2 以上では、同じ読み条件でも探索ごとに評価値や読み筋が変わることがあります。そのため同じ条件で読んだ台帳どうしを合流すると、同じ局面の値の違いが食い違いとして扱われます (`import-journal` の既定の `--on-conflict reject` では止まります)。木の標準の読みには既定の 1 を使ってください。

指紋が違っても、台帳は条件の違う読みを使い回します。`require_condition` の無い木は、自分の読み条件と同じ指紋の読みがあれば `nodes_limit` によらずそれを使い、無い局面だけ別の条件の読みのうち 有効なノード数（ノード条件の上限、時間条件の実測）の大きい読みを使います。`borrow value` は `--fingerprint` を省くと優先する条件が無く、局面ごとに全条件の読みから 有効なノード数（ノード条件の上限、時間条件の実測）の大きい読みを選びます (指定すればその条件の行だけを読みます)。`import-journal` は既定で全条件の読みを取り込みます。標準の読みと混ぜたくない 2 以上の読みは、別の state・別の台帳・別の出力先で読み、標準の台帳へ取り込まず、その木を標準の元データに登録しないでください。取り込む場合は `--fingerprint` か `--exclude-readings` で選びます。同時に全 worker が探索するときのスレッド数は、稼働中の worker 数 × `--threads` です。

`--out-root` は対象の出力の根で、state に固定されます (再開で変えると起動を拒否)。`--opp-n` (既定 2)・`--stop` (300)・`--stop-run` (1、1〜10)・`--rounds` (3)・`--extend` (0、0〜200)・`--extend-rounds` (1、0〜10)・`--settle-rounds` (0、0〜499)・`--draw` (0) は、キューの行で `opts` を省いた項目の既定です。読み条件は state に固定しません。エンジン・モデル・SPSA パラメータ・nodes・MultiPV・千日手の値・Hash・Threads を変えても、同じ state と台帳で再開できます。保存済みの読みは、それぞれ読んだときの条件を保持します。

木は実行中、各局面で最初に使った読みを保持します。後からその木自身の条件の読みが届いても差し替えず、再構築した木では優先条件を選び直します。同じ局面を異なる条件で読む要求は順に処理します。`require_condition` のない木が先に読みを要求し、後の `require_condition` のある木が自身の条件で読み直すことがあります。

### 対象のキュー

**`tree enqueue` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--state PATH` | 必須 | 受付と進みを保存するディレクトリ |
| `--repair` | off | 末尾の書きかけの行 (最後の改行より後) だけを切り詰める（--id・--from と併用不可） |
| `--from PATH` | — | 複数の行 (JSON Lines) を全部検査してからまとめて足す（--id と併用不可） |
| `--id VALUE` | — | 木の識別子。--from か --repair を使わないときに必要 |
| `--root VALUE` | — | `sfen <盤> <手番> <持駒> <手数>` か `startpos moves <USI の手順>`（1 件ずつ追加するときは必須、--from・--repair と併用不可） |
| `--own VALUE` | — | b / w / bw（1 件ずつ追加するときは必須、--from・--repair と併用不可） |
| `--depth N` | — | 通常の展開の段数（0〜20）（1 件ずつ追加するときは必須、--from・--repair と併用不可） |
| `--priority N` | — | 小さいほど先 (目安: 0 = 急ぎ、100 = 既定、1000 = 空きを埋めるだけ)（0〜1000000、省略時は 100、--from・--repair と併用不可） |
| `--hold` | off | 木を保留にする（--from・--repair と併用不可） |
| `--game VALUE` | — | 根からの実戦の手順 (USI を空白区切り)。複数指定可（--from・--repair と併用不可、繰り返し可） |
| `--opp-n N` | — | 相手の手番で辿る候補手の数（1〜8、--from・--repair と併用不可） |
| `--stop CP` | — | 展開を止める評価値の絶対値（1〜30000、--from・--repair と併用不可） |
| `--stop-run N` | — | 同じ符号で stop 以上の局面がこの数だけ続いたら止める（1〜10、--from・--repair と併用不可） |
| `--rounds N` | — | 伸ばし直す回数の上限（0〜10、--from・--repair と併用不可） |
| `--draw CP` | — | 循環に入る手の値（−30000〜30000、--from・--repair と併用不可） |
| `--draw-black CP` | — | 先手番の局面で循環に入る手の値。省くと --draw（−30000〜30000、--from・--repair と併用不可） |
| `--draw-white CP` | — | 後手番の局面で循環に入る手の値 (後手の利得)。省くと --draw（−30000〜30000、--from・--repair と併用不可） |
| `--extra VALUE` | — | 根で伸ばす手。複数指定可（合法手を最大 8 手、--from・--repair と併用不可、繰り返し可） |
| `--memo VALUE` | — | 木に添える自由記述（--from・--repair と併用不可） |

読む対象は `<state>/targets.jsonl` (JSON Lines、追記型) に `book_mine tree enqueue` で足します。serve は動いたまま新しい行を受け付けます。

```bash
book_mine tree enqueue --state /path/to/state --id p12_w \
  --root "sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1" \
  --own w --depth 6 --priority 100 \
  --game "7g7f 8c8d 2g2f" --opp-n 2 --stop 300 --rounds 3 --extra 5i6h --memo "局 24"
# {"start":0,"end":243,"lines":1}   ← 受領 (この追記のバイト範囲と行数)

book_mine tree enqueue --state /path/to/state --from more.jsonl   # 全行を検査してからまとめて追記
book_mine tree enqueue --state /path/to/state --repair            # 末尾の書きかけの行だけを切り詰める
```

| 項目 | 内容 |
|---|---|
| `id` | `[A-Za-z0-9_-]{1,64}`。出力先の dir 名。大小文字だけが違う id は拒否 |
| `root` | `sfen <盤> <手番> <持駒> <手数>` か `startpos moves <USI の手順>`。合法でなければ拒否 |
| `roots` | 追加の根の配列 (形は `root` と同じ、`root` と同じ手番に限る)。CLI の引数は無く `--from` の行で渡す。`borrow cut` が段 0 の行で使う |
| `own` | `b` / `w` / `bw`。`bw` は先手と後手の 2 本の木 (読みは台帳で共有)。2 本は一緒に受け付けるか一緒に拒否する |
| `depth` | 0〜20。0 は根 (と `roots`) を読むだけで伸ばさない |
| `priority` | 0〜1000000、小さいほど先。目安: 0 = 急ぎ、100 = 既定、1000 = 空きを埋めるだけ |
| `hold` | 真なら読まない (読みかけは読み終えて台帳に入れる)。解除で再開 |
| `game` | 根からの実戦の手順 (USI の配列の配列)。各手順の最初の `depth+1` 手を局面別に合わせる |
| `opts` | `opp_n` (1〜8)・`stop` (1〜30000)・`stop_run` (1〜10、既定 1、`stop` 以上が同じ符号で続いたら止める局面数。この項目を知らない古い serve・enqueue は行を拒否する)・`rounds` (0〜10)・`extend` (0〜200、段の上限の先を一本道で延ばす手数)・`extend_rounds` (0〜10、既定 1、延長区間の伸ばし直し回数)・`settle_rounds` (0〜499、既定 0、伝播後の線の追加読み回数)・`draw`・`draw_black`・`draw_white` (−30000〜30000)・`extra` (根で合法な手、8 手まで。こちらの手番の根では MultiPV 内の手だけを伸ばす)・`multipv` / `nodes` (正数)・`require_condition` (真偽値、既定 false) |
| `memo` | 自由 (道具は読まない) |
| `group` | 一緒に読み切りたい木のまとまりの名前 (制御文字を含まない 1〜128 バイト)。serve は使わず、`tree queue-review` の再採点と `--group-table` が読む。この欄を知らない古い serve は行を拒否する |

`opts.multipv` / `opts.nodes` は同じ serve の中で木ごとに指定できます (例: `"opts":{"multipv":5,"nodes":2000000000,"require_condition":true}`、`enqueue --from` で渡します)。木の読み条件は serve の設定の MultiPV・nodes を置き換えたものです。既定では、台帳にその局面の読みがあれば条件を問わず再利用します。同じ局面に複数の読みがある場合は木の条件と同じ指紋の読みを優先し、無ければ 有効なノード数が最大の読み、同点なら PV 行数が最多の読み、さらに同点なら指紋の文字列が最小の読みを使います。新しいモデル・エンジンを優先したいときは serve の既定条件を変更してください。木は自身の条件を優先します。`require_condition:true` では、その木の条件と完全に同じ指紋の読みだけで読み済みと判定し、無ければその条件で読み直します。

- 行は差分でなく完全な指定で、同じ `id` では検査を通った最後の行が有効です。`root` と `own` は `id` ごとに固定で、変えた行は拒否します (別の `id` で足す)。拒否した行は `targets.status.json` の `rejected` (バイト範囲・`id`・理由) と ALERT に残り、有効な定義は前のままです。
- `--from` の入力内で同じ `id` が重複すると、id と重複した両方の行番号を示して、追記前にエラーにします。既に受付にある id と同じ行は、定義・hold・priority などの差し替えとして受け付けます。
- enqueue は行の形と局面・手順の合法性を serve と同じ関数で検査し、通らなければ何も書かずに非 0 で終わります。`<state>/targets.lock` を取ってから、末尾が行の境界であることを確かめ、まとめて 1 回で追記して fsync し、受領を標準出力に出します。末尾に書きかけの行があれば何も変えずに非 0 で終わるので、`--repair` で切り詰めてください (切り詰めた中身を標準エラーに出します)。書き込みが途中で失敗したときは受領を出しません。どこまで入ったかは、キューの改行で終わった行と `targets.status.json` の `processed_bytes`・`rejected` で確かめます。
- キューは手で書いてもかまいませんが、検査と lock がありません。serve は `targets.lock` を共有で取ってから最後の改行までを読み (enqueue の追記と fsync が終わった行だけを読む)、書きかけの行は次の周回に回します。処理済みの範囲の内容が変わったら、戻るまで受付を止めて ALERT と `targets.status.json` の `queue_error` に書きます (読みは続けます)。キューが通常のファイルでない場合も同じです (起動時にリンクなら起動を拒否します)。戻せないとき (処理済みの行が失われたときなど) は、新しい state dir で起動して `--journal` で同じ台帳を指定し、続けたい対象を足し直します。
- 段数・`opts`・`game` を変えた行は、既定で解決した定義が今の世代と違うので新しい世代を作り、既定では台帳にある局面は読み直しません (`require_condition:true` は同じ条件の読みが必要です)。priority・hold・memo・group だけが違う行は世代を変えません。`opts` を省いた項目は、その行を処理したときの serve の既定で解決して保存します。ただし `multipv` / `nodes` は省略のまま保存し、起動のたびに serve の現在の `--multipv` / `--nodes` を使います。この既定を変えると省略した木の読み条件も変わり、`require_condition:true` の木はその条件で読み直します。`multipv` / `nodes` 以外の起動時の既定を変えた後に priority だけを変えた行を足すと、解決後の値が変わって新しい世代になります。世代を変えたくないときは解決済みの値を `opts` に書いてください。

### `tree seeds`: 自己対局から次に読む根を作る

**`tree seeds` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--games PATH` | 必須 | tournament の棋譜。正準パス (canonicalize) が同じ入力の重複は除く（繰り返し可） |
| `--unpaired` | off | 先後交換ペアを要求せず、csa_client などの完了局 (`black_win` / `white_win` / `draw`) を 1 局ずつ採用する。sweep・chance・early/late と offset の最低局数は同じ規則 |
| `--out JSONL` | 必須 | キューに積む行の出力先 |
| `--table TSV` | 必須 | 判断用一覧の出力先 |
| `--tag VALUE` | 必須 | id の先頭。[A-Za-z0-9_-] の 1〜40 文字 |
| `--depth N` | `6` | 木の段数 (0〜20)。`game` は根から最大 depth+1 手 |
| `--opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--rounds N` | — | 読み直しの回数（0〜10）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--offsets N` | `0,6,12` | 起点から根までの手数。0 は常に含む。重複は除く（カンマ区切り） |
| `--min-games-offset N` | `2` | 0 より先の根に必要な局数 (正数)。同じ側の種で、同じ起点からその根までの全手順が一致する局だけ数える |
| `--max-lines N` | `3` | 根の `game` の最大本数 (正数)。その手順を通った局数の降順、同数なら USI 手順の文字列順 |
| `--collapse-plies N` | `30` | 起点からの早い崩れを見る手数 |
| `--collapse-cp CP` | `150` | 早い崩れとする不利な評価値の絶対値 (正数) |
| `--priority-early N` | `2` | early・sweep・chance の固定優先度（0〜1000000）。小さい値から処理 |
| `--priority-late N` | `100` | late の優先度の開始値（0〜1000000）。小さい値から処理 |
| `--chance-cp CP` | — | 正数。勝たなかった側が途中でこの評価値以上になった局から追加の根を作る |
| `--chance-back N` | `6` | 閾値に初めて届いた手の何手前を根にするか (0 以上)。起点より前には戻らない |
| `--sweep-loser` | off | 先手全勝の起点から全敗した後手側 (`own=w`) の根を作る。優先度は `--priority-early`、表の class は `sweep` |
| `--opp-freq PATH` | — | `master walk` と同じ、手数を除いた SFEN 順のテキスト頻度定跡。手の count の合計を根の局数とする |
| `--opp-book PATH` | — | `master walk` と同じ `.db` / `.ybb` の大きい定跡。根に手があるかを調べる |
| `--exclude-queue PATH` | — | `master walk` と同じ除外。id ごとに最初の行の根と `own` に固定して違う行は飛ばし、有効な行の `game` を合わせる (段数などそれ以外の欄は最後の有効な行)。段数 0 は除外に使わない。根・追加の根と側、および game の depth+1 手以内の自分の手番の局面と側が一致する行を除く（繰り返し可） |
| `--update-out PATH` | — | `--exclude-queue` が必要。同じ根・同じ own の既存行に不足する game を足した完全な行を出す（--exclude-queue が必要） |
| `--update-sources PATH` | — | `--update-out` が必要。更新行ごとの `id`・`source`・`added` を見出し付き TSV に出す（--update-out が必要） |

```sh
book_mine tree seeds --games matches/games.jsonl --games rematch/games.jsonl \
  --out seeds.jsonl --table seeds.tsv --tag holes \
  --depth 6 --opp-n 2 --stop 300 --rounds 3 --draw-black -70 --draw-white 70
book_mine tree enqueue --state tree-state --from seeds.jsonl
```

`tournament` の JSON Lines を読み、enqueue に渡す行を生成します。エンジンや稼働中のキューには触れません。
既定では同じ起点の先手が全勝なら出力せず、それ以外の起点では全局を `own=b` の種にし、後手勝ち・引分の局を
`own=w` の種にもします。起点は最初に `eval` が付いた move の `sfen_before` です。`eval` がなければ
その局は使いません。`--sweep-loser` を付けると、先手全勝の起点からも全敗した `own=w` の種だけを作ります。
その場合も根・offsets・局数の下限・手順の選択・除外・積み直しは通常の `own=w` と同じ規則です。
先手全勝でない起点の採否は変わりません (ただし sweep の根と同じ局面の `own=w` の根は 1 行に合わさり、その行の class は sweep、priority は `--priority-early` になります)。オフセット先の根も、その根を通る局がすべて先手勝ちなら `own=b` を出力しません。
`--chance-cp` を付けると、勝たなかった側 (先手勝ちなら後手、後手勝ちなら先手、引分なら両方) が
起点以降で初めて指定値以上の評価値を得た手から、`--chance-back` 手前の局面をその側の根に追加します。
起点より前には戻らず、起点と同じ局面になる場合は追加しません。評価値は early と同じ変換でその側から見た値にし、
詰みは通常の cp より強い勝ち負けとして扱います。exact primary のない eval は判定に使いません。
先手全勝の起点でも、後手の chance の根は `--sweep-loser` によらず作ります。
chance の根には `--min-games-offset` を適用せず、1 局から作ります。`--chance-cp` を省くと chance の根は追加しません。
起点と根の同一性は SFEN の手数を除いた局面で判断し、`startpos_idx` は使いません。

`--exclude-queue` は受付の順に渡してください。`--update-out` は、同じ id の行の `game` を全部合わせ、
最初に現れた順で同じ手順の重複を除きます。最初の行と `root` (局面と手数) か `own` が違う行は serve が拒否する行なので、合わせる対象にも最後の欄の元にもせず、警告を出して飛ばします。既存の木との重複を見る除外の判定も同じ規則で、有効な行の `game` を全部合わせて使います。それ以外の欄 (`priority`・`hold`・`depth`・`opts`・`memo` など) は、
指定ファイル順・行順で最後の行の値を使います。depth 1 以上で、
`root` の局面 (SFEN 手数は不問) と `own` の文字列が種と一致する行が対象です。
`own=bw` と種の `b` / `w` は一致しません。追加の根や `game` の途中の局面だけで一致する行は、除外するだけです。
既存行の `id`・`root`・`roots`・`own`・`depth`・`priority`・`hold`・`opts` を保持し、
統合した `game` の手順と順序を保持します。種の手順は既存 depth+1 手まで集計し、局数降順、同数なら USI 手順の文字列順で
先頭 `--max-lines` 本を選び、統合した `game` の最初の depth+1 手と一致しないものだけを末尾に足します。
「追加 N 本」は統合後に新しく足した本数です。追加本数を memo の末尾にも付け、追加がなければその行を出しません。更新行は id 順です。
標準出力に更新 id ごとの元ファイルのパスと追加本数を出します。
`--update-sources` を指定すると同じ内容を `id<TAB>source<TAB>added` の TSV に id 順で保存します。
`source` は指定順で最後の有効な既存行を読んだ `--exclude-queue` のパス、`added` は新しく足した進行の本数です。
追加のない id は含めず、更新行がなければ見出しだけを出します。
元ファイルがある台の state に、その id の更新行だけを `tree enqueue --from` で積み直してください。
複数台の更新行を一つの state にまとめて投入しないでください。

```sh
book_mine tree seeds --games matches/games.jsonl --out seeds.jsonl --table seeds.tsv --tag holes \
  --exclude-queue machine-a/targets.jsonl --exclude-queue machine-b/targets.jsonl \
  --update-out updates.jsonl --update-sources update-sources.tsv
```

`--unpaired` を省略した場合、結果の有効性は `analyze_selfplay` と同じペア受領処理を使います。ファイルごとに `(pair_index, attempt)` の
両スロットが揃い、どちらにも `error=true` がない組だけを使い、重複スロットは最初の結果を保持します。
`outcome=in_progress` の局は種から除外し、その件数を標準出力に警告として出します。同じペアの完了局は使います。
片スロットだけの組や失敗した attempt のもう一方の局も使いません。pair の情報がない旧形式では result の
出現順の `seq/2`・`seq%2` にフォールバックします。並列ログでは明示 pair のある現行形式を使ってください。
複数の成功 attempt があれば analyzer と同じくそれぞれを使います。ファイルをまたぐペアの結合はしません。

オフセットの局数検査を通した後、根の局面と `own` ごとに合流をまとめます。根の SFEN 手数は最小値です。
同じ局が複数の経路で同じ根に来ても局数は 1 と数えます。id は walk と同じ
`<tag>_<根のSFEN手数>_<局面のSHA-256の先頭16桁>_<b|w>` です。

局ごとに、起点から指定手数以内に終局したか、その範囲の `eval.last_exact_primary.score` が
最終的に負けた側から見て `-collapse-cp` 以下なら early と判定します。引分の局は、どちらかの側から見て
その閾値以下になれば early です。同じ局から作る種には own によらず同じ判定を使い、
根を通る種の局のどれかが early なら、その根と own の行を early にします。
先手全勝の起点から採用した種があれば、合流後も class は `sweep` とし、early と同じ優先度・並びで扱います。
chance の根も同じ局面・own の根に合流し、手順の選択、除外、積み直し、外部定跡の重みは既存の根と同じです。
class は `chance`、優先度は `--priority-early` です。early・sweep と合流すれば既存の class を保持し、late との合流では chance にします。
`--sweep-loser`・`--chance-cp` 指定時は標準出力の先後別の要約にもそれぞれ sweep・chance の行数を追加します。
評価値は指した側からの値を先後に合わせて使い、両エンジンの読みを対象にします。起点の読みを距離 0 とし、
距離 collapse-plies の読みも含めます。終局は起点の手を 1 手目として数えます (result の `plies`、省略時は最後の move の `ply`)。詰みは通常の cp より強い
勝ち負けとして扱い、exact primary のない eval は崩れの判定には使いません。

残りは late で、重みは **頻度定跡の根の局数 + 大きい定跡に根の手があれば 1** です。
外部定跡を指定したときは、出力する late 全体を重み降順 (同数は own、局面キー順) に並べ、
0 始まりの順位を priority-late に足します。どちらも指定しないときは late の優先度は一定です。
優先度がキューの上限 1000000 を超える指定はエラーになります。

TSV の列は `own`、`root_ply` (SFEN 手数)、`priority`、`class` (early/late/sweep/chance)、`games` (根を通る種の局数)、
`key` (手数なし SFEN)、`game_ids`、`weight` です。`game_ids` は `ファイル番号:game_id` の文字列順で
先頭の最大 8 件をカンマで並べ、`;total=総局数` を付けます (例: `0:1,0:10;total=2`)。
全 ID の一覧ではなく決定的な見本です。総局数は `games` 列と同じです。
ファイル番号は正準パスにして重複を除き、その文字列順に並べた入力の 0 始まりの番号です。
除外した根は TSV にも出しません。標準出力には側ごとの除外数・class ごとの出力行数と合計を出します。

入力は行単位で走査し、結果の選別、全勝起点の判定と接頭手順の局数検査、根の集計のため計 3 回読みます。
結果の選別後は有効なスロットの ID と結果行のバイト位置だけを残し、結果本体は終局行で読み直します。
同じ ID の除外結果が先行していても、最初の手順と採用した結果を組み合わせます。
保持するのはペア受領の状態と有効 ID・結果行の位置、終局していない局の手順、起点・接頭手順・根・手順の種類ごとの集計です。
根ごとには局数と最大 8 件の ID、手順ごとには局数だけを保持します。根や手順が同じ局を追加しても、
その集計が保持する ID の数は増えません。出力は入力が同じならバイト一致します。

### 世代と出力先

対象の出力は `<out-root>/<id>/<own>/g<世代>/` です。前の世代の dir は残し、その `STATUS` を `SUPERSEDED` にします (中身は消しません)。後段 (登録) には `book_mine tree wait` の出力か `targets.status.json` で、**今の世代かつ `ready=true`** の出力先だけを渡してください。各世代の dir には記録として根と手順の `paths.record.tsv` (paths.tsv 形式) を書きます。serve はこれを入力に使いません。replay に使うときは dir の外へ写してから指定します。

serve は出力の根の `serve.lock` を終了まで保持し、根の下はその serve だけが書きます (対象の数によらず lock は 1 つ)。同じ出力の根で 2 本目の serve は起動できません。`tree replay` は出力先の `tree.lock` を取り、上の階層に `serve.lock` があればそれも取ってから書くので、serve が動いている間は根の下へ replay できません。`serve.lock` がシンボリックリンクなど通常のファイルでなければ、serve も replay も拒否します。serve は世代の dir を用意する (前の世代を SUPERSEDED にする) ときにその dir の `tree.lock` を一時的に取るので、serve より前に始まった replay が終わるまでその対象を用意しません。前の世代の dir の SUPERSEDED は書けなければ次の周回でやり直し、消された前の世代の dir は作り直しません。入力の照合に成功した後のエンジン起動失敗は局面の失敗に数えず、読みが成功するまで ALERT に 1 回だけ書いて、次の周回で起動し直します。入力ファイルの消失や読取り失敗 (開けるファイル数の上限を含む) は再試行せず、serve 全体を非0で停止します。出力の根が台帳・state の中にあれば起動を拒否し、対象の出力先が台帳・state と重なる行と、出力先の途中・生成物がシンボリックリンクの行は拒否します。

### 受け付けとチェックポイント

`<state>/accepted.json` がチェックポイントです。有効な定義 (`id`・手番・解決済みの定義・出力先・世代・受付順・priority・hold)、キューを処理した位置 `processed_bytes` とそこまでの sha256、確定した拒否の一覧を、新しい行を処理するたびに 1 回の原子的な書き込みで確定します。副作用 (前の世代の SUPERSEDED、新しい世代の dir・lock・`QUEUED`、列の作り直し) はチェックポイントの後に行い、どれも冪等です。チェックポイントの前に落ちた行は次の起動で処理し直し、後に落ちたら副作用だけをやり直します。過去の行は再適用しません。inbox の TOML で受け付けていた頃の state (`accepted.json` が配列) からは再開できません。新しい state dir で起動し、古い台帳を `--journal` で指定してください。

列は局面ごとに、それを求める保留でない木の `(priority, 受付順, 段)` の最小を選び、`(priority, 受付順, 段, key)` の順に並べます。受付順は `id` が最初に受け付けられた順で、世代を変えても変わりません。空いた worker に先頭から割り当て、読みかけの worker は取り戻しません (優先度の高い対象の次の局面は、実行中の読みが終わるまで待つことがあります)。同じ局面の要求は優先する木の条件から読み、異なる条件の読みは直列に実行します。`require_condition:false` の木どうしでは 直接の読みを共有し、`true` の木にはその木の条件で読んだ結果が必要です。

### 状態と待機

**`tree wait` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--state PATH` | 必須 | 受付と進みを保存するディレクトリ |
| `--receipt VALUE` | 必須 | enqueue が出した受領 (JSON 1 行) |
| `--ids VALUE` | — | 終わりを待つ id (カンマ区切り)。省くと全対象。受領の範囲で足した id は必ず含める |

`<state>/targets.status.json` は 1 回の原子的な書き込みで出す 1 つの JSON です: `run_id`、`processed_bytes`、`processed_sha256`、`all_ended`、`targets` (対象ごとに `id`・`own`・`generation`・`priority`・`hold`・`state`・`ready`・`read` (読んだ局面数)・`required` (要る局面数)・`out`)、`rejected`。`state` は `RESUMING / QUEUED / RUNNING / HELD / DONE / NOT_READY / FAIL`。`queue_error` はキューの受付が止まっている理由です (無ければ null)。`all_ended` は有効な木がすべて `DONE / NOT_READY / FAIL / HELD` のときに真 (0 本でも真) で、worker が止まったことは意味しません。serve は起動のたびに `run_id` (時刻と PID) を作り、起動ごとの lock `<state>/run/<run_id>.lock` を取って終了まで保持します (前の起動の lock ファイルは起動時に消します)。状態のファイルはこの lock を取った後にしか今の `run_id` で書きません。出力に触れる前にこのファイルを全対象 `RESUMING`・`ready=false` で書き直します (書けなければ起動をやめます)。`ready=true` はその世代の出力一式が揃ってから出します。書き込みに失敗したら ALERT に書いて次の周回でやり直します。

```bash
receipt=$(book_mine tree enqueue --state "$STATE" --from targets.jsonl)
book_mine tree wait --state "$STATE" --receipt "$receipt" [--ids p12_w,p11_b]
```

`wait` は次を同じ 1 回の読み取りで満たしたときに、対象ごとの `id`・`own`・`generation`・`state`・`ready`・`out` を JSON で出して 0 で終わります: `processed_bytes` が受領の `end` 以上、受領の範囲 `[start, end)` に拒否が無い、`all_ended` が真 (`--ids` を付けたらその対象と受領の範囲で足した `id` が終わった状態)、状態のファイルを書いた serve 自身が生きている (状態の `run_id` の起動ごとの lock が取られている)。受領の範囲に拒否があればその理由を出して非 0、serve が落ちていれば非 0 で終わります。範囲の外の拒否 (他の書き手の行や同じ `id` の過去の拒否) は見ません。受領の範囲が未処理のまま `queue_error` が 2 秒続けば、その理由を出して非 0 で終わります (チェックポイントを一時的に書けない場合も含みます。直した後に待ち直してください)。`--ids` に状態に無い id を渡すと (打ち間違いや、別の受領で足してまだ処理されていない id)、待たずに非 0 で終わります。状態のファイルが前の起動のもの (その `run_id` の lock が取られていない) なら、state の lock で新しい serve が動いているかを確かめ、動いていれば新しい状態が出るまで待ち、動いていなければ非 0 で終わります。lock は共有 lock で一瞬試すだけです (serve は起動時に state の lock を 1 秒ほど待ち直すので、待機と起動が重なっても起動は失敗しません)。

### `tree status`: 複数の台の進みと idle までの時間

**`tree status` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--state PATH` | 必須 | serve の状態 dir (繰り返し可) |
| `--journal PATH` | — | state と同じ順序の台帳 (指定する場合は同数)（繰り返し可） |
| `--json` | off | 結果を JSON で表示する |
| `--stale-hours X` | `2.0` | progress.json がこの時間より古い台を合計から除外する（有限の非負数） |

```bash
book_mine tree status --state state-a --state state-b \
  --journal ledger-a.jsonl --journal ledger-b.jsonl
book_mine tree status --state state-a --state state-b --json --stale-hours 2
```

`--state` の順に1行ずつ、最後に合計を出します。既定は Markdown の表、`--json` は1行1オブジェクトの JSONL です。
`--journal` は全体を省略するか、`--state` と同数を同じ順序で指定します。省略時は速さ・時間が `-` (JSON では `null`) になります。

- engine 稼働/全: `progress.json` の `key` がある worker 数 / 全 worker 数。
- 木: 読み中 (RUNNING) / 待ち (QUEUED) / 終わった (DONE + NOT_READY、括弧内はうち読めずに終わった NOT_READY) / 保留 (HELD)。NOT_READY は ready にならず終了した木で、待機・局面・残り・depth・idleまでの時間の計算には含めません。
- 局面: active な木 (RUNNING、QUEUED) の `read` / `required` の合計。可視の残りは各木の `max(required - read, 0)` の合計。
- 増加を含む残り: 指定した全stateの DONE の `read` を実績として共有します。同じ `(id, own)` は1件とし (`own=bw` の先後は別の木)、最大の `read` を持つ実績のdepth・extend・世代を使います (同値なら指定順で最初の実績)。対象の木と `(depth, extend, generation >= 2)` が同じで、`read >= 対象の required` の実績が10件以上あれば、その平均と80パーセンタイル (`sorted[int(0.8 * n)]`) を終了時の局面数とします。10件未満なら同じdepth・extendの全世代でやり直し、それも不足なら `required` を使います。各木の `max(予測局面数, required) - read` を0以上として合計します。
- 局面/時: 台帳の末尾から `provenance = "engine"` の有効な最新400件 (不足時はある分) の `reading.sec` の平均で、`worker総数 × 3600 / 平均秒` を計算します。prefetch・speculative の読みも含むので、実際に木が進む速さとしてはやや楽観的です。不正なJSON・形式不正・負のsecの行は飛ばします。サンプルなし・平均秒が0なら速さは不明です。
- 1 engine の NPS: 局面/時と同じ最新400件のうち、`reading.nodes` があり `reading.sec > 0` の行で `nodes / sec` の中央値を取ります (偶数件は中央2件の平均)。該当する行がなければ不明です。nodes の無い行も局面/時には含めます。
- 合計 NPS: 1 engine の NPS × 全 worker 数です。NPS は読む木ごとのノード上限によらず台の探索速度を表し、局面/時は読む木のノード上限に左右されます。どちらも prefetch・speculative の読みを含みます。NPS は100万単位、小数2桁で `0.75M` のように表示し、不明なら `-` です。
- idleまでの時間: 増加を含む残り (平均 / p80) を局面/時で割った時間です。合計は各台の残りの和 / 速さの和です。台ごとの終了時間の最大値ではなく、仕事を均等に配れる場合の目安です。合計対象に速さ不明の台があれば合計の速さ・時間も不明です。
- 深さ×木の数: `accepted.json` の受付済み定義を `(id, own, generation)` で照合し、active な木の深さごとの数を表示します。DONE の実績の深さにも同じ定義を使います。世代が一致しない木は深さ不明です。`accepted.json` が欠損・読めない場合は `targets.jsonl` の同じ id の最初の有効行を近似値として使い、状態欄と JSON の `reason` にその旨を出します。この近似では世代ごとの深さ変更は反映できません。キューの不正行・8 MiB を超える行・改行のない末尾は飛ばし、取得できない木は `不明` に入れます。

表では伸びを見込む残り局面数を整数に丸め、時間は小数第1位まで表示します。JSON の数値の精度は変えません。

DONE の実績は `depth`・`extend`・`settle_rounds` の組ごとに分けます。受付記録が使えない場合の延長は、キューの `opts.extend` と `opts.settle_rounds` (省略時はともに 0) からの近似です。

小さい木が先に完了するため、DONEに基づく増加推定は低めに偏ります。p80も終了時刻を80%の確率で保証する値ではありません。
読み取りはserveとロックを共有しないため、各ファイルの更新の間には短いずれがあり得ます。
台帳は64 KiBずつ末尾から読み、全体をメモリに載せません (1行は最大8 MiB)。末尾に改行がない行は完全なJSONとして読める場合だけ対象にします。

`targets.status.json`・`progress.json` や指定した台帳の欠損・読み取りエラーは `unreadable` と理由をその台の行に出し、他の台の処理を続けて終了コード0で終わります。
`progress.json` の更新から `--stale-hours` (既定2時間、有限の非負数) を超えた台は `stale` と表示します。
`stale`・`unreadable` は合計から除外します。合計 NPS は対象の台の合計 NPS を足し、合計行の 1 engine の NPS はそれを対象の全 worker 数で割ります。対象の台に NPS 不明があれば合計の NPS も不明で、worker 総数が0なら 1 engine の NPS は不明です。合計対象が0台なら合計行のstatusは `empty` で、速さ・時間は不明です。読み取れたstaleな台のDONEも推定の実績には含めます。

JSONLのキーは全行共通です。`kind` は `state` / `total`、`state` は指定パス (合計は `null`)、`status` は `ok` / `stale` / `unreadable` / `empty` (合計のみ)、`reason` はエラー理由または深さの近似値を使った通知 (通常は `null`) です。
数値は `workers_busy`, `workers_total`, `trees_running`, `trees_waiting`, `trees_done`, `not_ready`, `trees_held`, `positions_read`, `positions_required`, `remaining_visible`, `remaining_mean`, `remaining_p80`, `positions_per_hour`, `nps_per_engine`, `nps_total`, `hours_until_idle_mean`, `hours_until_idle_p80`。
`nps_per_engine`・`nps_total` は nodes/秒の数値で、不明なら `null` です。
`depth_histogram` はdepth文字列 (延長ありは `depth+extend`、settle ありは `depth+extend/settle=N`、不明は `不明`) をキー、木数を値にしたオブジェクトです。`unreadable` の個数欄は0で、合計には使いません。

### `tree queue-review`: 台ごとの残りと未着手の木を点検する

**`tree queue-review` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--box NAME=DIR` | 必須 | 台名と写しの dir（繰り返し可）。台名は ASCII 英数字・`_`・`-` のみで、空文字列・重複は不可 |
| `--rate NAME=N` | — | 台ごとの worker 1 つあたりの局面数/時（有限の非負数）。台ごとに 1 回指定でき、省略時は `--default-rate` を使う |
| `--default-rate X` | `1.44` | 台別に指定しない場合の worker 1 つあたりの局面数/時（有限の非負数） |
| `--box-rate NAME=N` | — | 台全体の局面数/時（有限の非負数）。台ごとに 1 回指定でき、worker 数と `--rate` による計算より優先する |
| `--cutoff RFC3339` | 必須 | 締めの時刻（例 `2026-01-01T18:00:00+09:00`）。実行時点からの時間を使い、過ぎていれば 0 時間 |
| `--tree-size N` | `92` | 木ごとの局面数の仮定 (正数) |
| `--walk-table <b\|w>=TSV` | — | `master walk --table` の表。同じ側の複数表は重みを加算（繰り返し可） |
| `--start-moves USI` | — | 初期局面からの開始手順（空白区切り）。表・memo がこの手順で始まる場合は二重に指さず、相対手順なら前に足す |
| `--value-floor X` | `0.001` | reach-high と reach-low、および再採点の C と D の境界 (以上が high / C)（有限の非負数） |
| `--table TSV` | — | 未着手の根ごとの分類表（通常の点検では必須、--boxes・--hold-out が必要） |
| `--boxes TSV` | — | 台ごとの残りと読める量の表（通常の点検では必須、--table・--hold-out が必要） |
| `--hold-out PATH` | — | 台ごとの hold 候補の JSON Lines を出す dir（通常の点検では必須、--table・--boxes が必要） |
| `--prefix VALUE` | `qrhold` | hold・計画・再採点・続きの JSONL と帯の表の名前の先頭。英数字・`_`・`-` |
| `--hold-class VALUE` | — | reach-low に加えて保留候補にする class（繰り返し可） |
| `--plan-out PATH` | — | 指定時だけ、台ごとの積み荷 `<prefix>_<box>.jsonl` と `<prefix>_plan.tsv` を作る。hold 候補とは別の出力先を使う |
| `--master PATH` | — | 再採点に必須の元データ (`moves.tsv`) |
| `--rerank-table TSV` | — | 全台の未完了・未失敗の木を再採点した表（--walk-table・--master が必要） |
| `--rerank-out PATH` | — | 台ごとの更新行 `<prefix>_rerank_<box>.jsonl`。priority・hold・group のどれかが変わる行だけを出力。`--add` があれば `<prefix>_rerank-add.jsonl` も出す。`--hold-out`・`--plan-out` と併用不可（--walk-table・--master が必要、--hold-out・--plan-out と併用不可） |
| `--rerank-keep-below N` | `10` | 現在の priority が N 未満なら再採点では値を変えず、新たな hold を付けない。group 揃えと段の表による priority の変更は適用する。hold 解除の候補には含める（--walk-table・--master が必要） |
| `--rerank-tiers TSV` | — | 再採点の後に当てる段の表 ([段の表](#段の表---rerank-tiers))。`--rerank-table`・`--rerank-out` のどちらかが必要（--walk-table・--master が必要） |
| `--group-table TSV` | — | 受付行の `group` ごとの、締めまでに読み切る見込みの表。再採点と一緒なら再採点後の見込みも出す |
| `--boost-queue JSONL` | — | `tree seeds` などの行の root・roots を重要度が上がった局面として扱う（--walk-table・--master が必要、繰り返し可） |
| `--target-black CP` | `50` | 先手の出口の目標。評価値がこの値以上なら達成（`--walk-table`・`--master` が必要） |
| `--target-white CP` | `80` | 後手の出口の目標。評価値がこの値未満なら達成（`--walk-table`・`--master` が必要） |
| `--max-ratio X` | `0.95` | 計画の残り/読める量の上限。有限の非負数（--plan-out が必要） |
| `--box-deadlines` | off | 台の dir の `deadline` (Unix 秒の整数 1 行) と cutoff の早い方を締めにする。無い台は cutoff |
| `--condition NAME=LABEL` | — | `--box` で指定した台ごとに 1 回まで（`--plan-out` が必要）。ラベルは省略時のみ空。同じ読み条件の台には同じラベルを付ける |
| `--add JSONL` | — | 新規の木の行。`tree enqueue --from` と同じ形。計画で割り振るか、再採点で既存の木と並べて採点する (`--plan-out`・`--rerank-table`・`--rerank-out` のどれかが必要)。繰り返し可 |
| `--update JSONL` | — | 既存の木への足し込み行。`tree seeds --update-out` の出力など（--plan-out が必要、繰り返し可） |
| `--not-ready-out PATH` | — | NOT_READY の続きの候補を台ごとの `<prefix>_not_ready_<box>.jsonl` に出す。`--not-ready-table` と一緒に指定（--not-ready-table が必要） |
| `--not-ready-table TSV` | — | 全 NOT_READY の木の判定表。`--not-ready-out` と一緒に指定（--not-ready-out が必要） |
| `--not-ready-sent JSONL` | — | 直前に送った続きの行。このファイル内の id は再送候補から外す。`--not-ready-out` が必要（--not-ready-out が必要、繰り返し可） |
| `--band-per-tree` | off | 受付の RUNNING・QUEUED の木を priority 順に 1 本ずつ数えた累積の帯。出力先と列は下記参照 |
| `--bands P,...` | `9,26,60,120` | 計画の帯の上端の priority (重複のない昇順)。`<prefix>_bands.tsv` の区切り（--plan-out が必要、カンマ区切り） |
| `--balance-priority P` | — | 両方で指定。P 以下の帯の読み終わり時間が H 時間を超える台から木を移す（--plan-out・--balance-hours が必要） |
| `--balance-hours H` | — | 有限の非負数。P 以下の帯の読み終わり時間が H 時間を超える台から木を移す（`--balance-priority` が必要） |
| `--move-max-ratio X` | `1.0` | move・balance の移し先の、移した後の台全体の残り/読める量の上限。0 以上。`inf` で上限を外す（--plan-out が必要） |
| `--move-band-factor F` | `1.0` | move・balance の移し先の帯の読み終わり時間の上限を、移す前の全台の同じ帯の読み終わり時間の最大の F 倍にする。0 以上。`inf` で上限を外す（--plan-out が必要） |
| `--update-size N` | `30` | hold false の台へ足し込みを送る id あたりの追加局面数の仮定（--plan-out が必要） |

複数の台の受付と進みの写しを読み、締めまでに読める量、未着手の木の到達の重みと重複、
保留候補の行を出します。受付や稼働中の serve には書き込みません。

```sh
book_mine tree queue-review \
  --box box-a=/path/to/box-a --box box-b=/path/to/box-b \
  --rate box-a=1.44 --box-rate box-b=20 \
  --cutoff 2026-12-01T09:00:00+09:00 \
  --walk-table b=walk-black.tsv --walk-table w=walk-white.tsv \
  --table queue-review.tsv --boxes queue-boxes.tsv --hold-out hold-candidates
```

各台の dir には `enqueue/*.jsonl` と、その受付の受領 `<file>.jsonl.receipt`
(`{"start":0,"end":100,"lines":1}` の形)、`fetch/progress.json` を置きます。
受領名は `<file>.receipt` でも読めます。同じ JSONL に両方の受領名がある場合はエラーです。
受領のない JSONL は読みません。受領の `start` が小さい順に読み、同じ id は最後の行を使います。
受領の範囲の重なり・行数違い、受付と progress の対象・own・priority・hold の不一致はエラーです。
受付と progress は同じ時点の写しを用意してください。
`fetch/progress.json` が無い台 (立てた直後で最初の回収がまだの台) は、読んでいる木が 0 本の空の台として扱い、
受付の木をすべて未着手 (read 0) として数えます。その旨を標準エラーに 1 行出します。worker 数が分からないので、
`--box-rate` を渡さない限り速さは 0 で、`--plan-out` では `--box-rate` が無いとエラーにします。progress がある台の受付と progress の不一致は、上のとおりエラーのままです。
受付の受領の範囲に serve が拒否した行がないことが前提です。`tree wait` などで確かめてください。

`--update`・`--condition`・`--balance-priority` と、明示指定する `--max-ratio`・`--update-size`・`--bands`・`--move-max-ratio`・`--move-band-factor` には `--plan-out` が必要です。
`--box-deadlines` は計画を出さない場合にも `--boxes` の hours・capacity・ratio に反映します。

`--not-ready-out` と `--band-per-tree` は、それぞれ通常の点検引数を省略して単独で使えます。
この 2 つを指定すると、各台の `fetch/targets.status.json` も読みます。受付と status の id・own を照合し、
priority と hold は受付の最後の行を使います。速さは通常の点検と同じ `--box-rate`、または
`--rate` / `--default-rate` と worker 数から求めます。実測値を使う場合は `--box-rate <NAME>=<局面/時>` で渡してください。

```sh
book_mine tree queue-review \
  --box box-a=/path/to/box-a --box-rate box-a=20 \
  --cutoff 2026-12-01T09:00:00+09:00 --tree-size 150 \
  --not-ready-out continuations --not-ready-table not-ready.tsv \
  --not-ready-sent previous-continuations.jsonl --band-per-tree --prefix next
```

続きの候補は hold でない NOT_READY の木です。受付の最後の JSON 行を写し、`opts.rounds` だけを 6 にします。
同じ主根 (`root`)・同じ own の DONE、または稼働中の台で hold でない RUNNING・QUEUED の写しがあれば「手当て済み」です。
追加の根 (`roots`) だけの一致では手当て済みにしません。
台の dir に `END` があれば稼働中には数えません。照合対象は `--box` で渡した台です。判定する木の台が終わっていたら「終わった台」として送りません。
終わった台で DONE になった写しを手当て済みに数えるには、終わった台も `--box` に渡します
(その台の `fetch/targets.status.json` と受付が揃っている必要があります)。
`startpos moves ...` の根は手順を指して局面に直し、通常の queue-review と同じ局面キーで照合します。
受付の `opts` が無い木、既に rounds が 6 以上の木、`--not-ready-sent` の id も候補から外します。
その木の priority 以下の受付の帯に `tree-size` を足した時間が cutoff を越える木は「帯で回らない」です。
own が `bw` の受付行は両側を判定し、両方とも「送る」のときだけ 1 行出します。
片側だけが候補なら表に「片側だけ候補」と記し、JSONL には出しません。
`--plan-out` と併用し、計画と続きの JSONL の両方に同じ id が出る場合は、競合として全出力の書き込み前にエラーにします (宛先の台が違う場合も含みます)。
計画を送信し、受付の写しを更新してから続きの候補を作ってください。
NOT_READY ごとに独立に判定し、同時に選ばれた別の続きの候補の量は足しません。
表には hold の木も含め、判定・理由・台・id・own・priority・read・required・rounds・帯の量と時間・締めまでの時間・手当て済みの写しを出します。

`--band-per-tree` の表は `<prefix>_band_per_tree.tsv` です。出力先は `--plan-out`、`--rerank-out`、
`--not-ready-out`、`--hold-out` の順で最初に指定された dir です。それらが無ければ
`--group-table`、`--rerank-table` の順で最初に指定された表と同じ dir に出します。
単独で帯だけを出す場合は標準出力が TSV になります。
hold でない RUNNING・QUEUED の各木を受付の priority 順に並べ、
`max(tree-size, required) - read` (負になる場合は 0) の累積を速さで割ります。
同じ priority の木は status の並び順を保ちます。その priority 以下の全量は、同じ priority の最後の行で読めます。
列は `phase`・`box`・`id`・`own`・`priority`・`source`・`remaining`・`cumulative`・`rate`・`hours`・`cutoff_hours`・`over` です。
`source=accepted` は受付の木、`source=send` は送る予定の行、`over` は締めを越えるかの真偽です。
`phase=before` が受付の帯です。`--plan-out`、`--rerank-out` または `--not-ready-out` と併用すると、
送る行を反映した `phase=after-send` も出します。同じ id・own の受付分は送る行で置き換え、
hold を付ける行なら受付分を外します。同じ id・own を複数回送る場合は最後の行を使います。
送る行は own ごとに 1 本 `tree-size` です。ただし同じ id・own の status がある行は、
read の値によらず `max(tree-size, required) - read` (負なら 0) を使います。
送る行は出力の種別ごとに持つ宛先の台で照合します。台名が `a` と `not_ready_a`、`rerank_a` のように重なっても、別の台の行は加算しません。
宛先が未定の `<prefix>_rerank-add.jsonl` は、台別の帯には加算しません。
通常の `--bands` による帯の区切りと、その計画判定は変わりません。

計画の例 (通常の点検引数に追加):

```sh
--plan-out dispatch --prefix batch01 --max-ratio 0.95 --box-deadlines \
--condition box-a=model-a --condition box-b=model-a \
--add new-trees.jsonl --update extra-lines.jsonl --update-size 30
```

再採点は `--rerank-table`・`--rerank-out` の片方だけでも使えます。`--master <moves.tsv>` と、再採点の対象の木の own ごとの `--walk-table b=...` / `--walk-table w=...` が必要です。対象に b と w の両方があれば両側の表を指定してください。対象の側の表が無い場合はエラーにします。
`--rerank-out` は `--hold-out`・`--plan-out` と併用できません。同じ最新の受付行から作る更新を順に積むと、後の行が前の priority・hold を上書きするためです。別々に実行し、先の更新を受け付けた後の受付を次の入力に使ってください。`--rerank-table` だけなら点検・計画と併用できます。
再採点だけなら `--table`・`--boxes`・`--hold-out` を省略できます。通常の点検を出す場合はこの 3 つを揃えます。

```sh
book_mine tree queue-review \
  --box box-a=/path/to/box-a --box box-b=/path/to/box-b \
  --cutoff 2026-12-01T09:00:00+09:00 \
  --walk-table b=walk-black.tsv --walk-table w=walk-white.tsv \
  --master moves.tsv --rerank-table rerank.tsv --rerank-out rerank --boost-queue seeds.jsonl
```

再採点は memo の手順を使わず、受付の root の局面と progress の own で判定します。
reach は同じ側の walk の到達重み、failing はその局面を通る目標未達の行の重みの合計です。
branch は元データの逆辺を根から最大 16 手たどり、同じ own の walk に重みのある局面が見つかったときの補完重みです。
own の手番では main・alt の辺だけ、相手の手番では record を含むすべての辺をたどります。
到達した局面の reach に、経路中の own の alt 1 回につき 0.5 を掛け、候補の最大を採用します。
重みのある局面に着いた経路はそこで止めます。根自体に重みがあれば branch=reach です。
branch_ply は採用した局面から根までの手数です。同じ重みなら短い経路を採用し、候補がなければ両列とも 0 です。
すべての木の逆探索を段ごとにまとめ、各段で元データを逐次読みします（最大 16 回）。元データ全体の逆辺は保持せず、探索中の局面と木ごとの訪問済み局面・alt 数だけを保持し、alt 数が減る場合だけ再訪します。
区分の判定には `effective = max(reach, branch)` を使います。
未達は `entry_value_black` が空でなく、b の表で target-black 未満、w の表で target-white 以上の場合です。
列がない古い walk 表は failing=0 として扱います。開始手順より前の局面は集計に含めません。

| class | 条件 (上から優先) | priority の基準 |
| --- | --- | --- |
| A | failing ≥ 0.005、または boost の根 | 10 |
| B | effective ≥ 0.005 | 40 |
| C | effective ≥ value-floor | 100 |
| D | 上記以外 | 現在値を保持 |

A〜C の priority は `min(現在値, 基準 + min(root の手数 / 5 の切り捨て, 19))` とし、数字を小さくする変更だけを提案します。
D の priority は保持します。
居場所と棚上げは finished・failed を含む全台の行から判定します。同じ id・own がどこかの台で finished または failed なら、その側は表にも更新行にも出しません。
同じ id・own が複数台にある場合、hold でない台を居場所とし、他の台の hold 行は表にも出しません。
全台で hold なら棚上げとし、`--box` の指定順で最初の台だけを対象にします。
棚上げの未着手の A〜C は hold を外します。ただし、別の id で根の局面 (盤・手番・持ち駒、`root` の局面だけで `roots` は見ない) と own の側が同じ木 (名前を変えて移した写し、同じ台のものも含む) が
`--box` のどれかの受付か `--add` にあり、その写しが hold でない (読んでいる・読み待ち) か finished・failed なら hold を外しません。
写しがどれも hold なら、`--box` の順 (同じ台の中は progress の順、`--add` は最後) で最初の木だけを外す候補にし、ほかは hold のまま残します。
その最初の木が読み途中で hold を保持する場合や D の場合は、どの写しの hold も外れません。
`own=bw` の行は先後それぞれの側で照合し、片側にでも写しがあれば (その側の区分によらず) 受付行ごと hold を残します。
照合は `--box` に渡した台だけで行うので、写しが渡していない台にあると見つかりません。D に新たな hold を付けるのは、read=0・hold=false・effective=0 で、
現在の priority が `--rerank-keep-below` 以上の場合だけです。
read > 0、または worker の key がその木の roots の局面に一致する木は読み途中とみなし、hold を保持します。更新行は最新の受付行の priority・hold だけを変えた写しです。
`--add` の木も再採点の対象にし、既存の木と同じ区分・priority の規則で採点します。新しい木は居場所が 1 つの未着手の木として扱い、
hold=true の行は全台 hold の木と同じく棚上げ (A〜C なら hold を外す)、hold=false の行は D かつ effective=0 で priority が `--rerank-keep-below` 以上なら hold を付けます。
受付済みの id や `--add` どうしで重複する id はエラーです。表では box が空、state が new です。
`--rerank-out` には、`--add` の全部の行を priority・hold だけ替えて `<prefix>_rerank-add.jsonl` に出します (変わらない行も出します)。
これを `--plan-out` の `--add` に渡すと、同じ物差しの priority で台へ割り振れます (計画は hold=true の行を読める量に数えず hold のまま置きます)。
`--add` の木も group 揃えに加わるので、同じ group の既存の木の priority が `--add` の木に合わせて小さくなり、台ごとの更新行に出ることがあります。
標準出力の区分・上げる/下げる・hold の数には `--add` の木も入ります。`--group-table` の rerank の行は台にある木だけを数え、`--add` の木は入りません。
同じ `group` の木は、受付行に書く最終の priority・hold (下の `own=bw` と読み途中の規則を当てた後) で、hold でない行の priority の最小にそろえます。
hold の行は最小の計算に入れず、priority も変えません。そろえるのは数字を小さくする変更だけで、`--rerank-keep-below` で保持する木にも当てます。
表の new_priority も、受付行が hold でなければそろえた値です。
`own=bw` は表では先後別に採点します。受付行の priority・hold は共通なので、JSONL は小さい priority を採用し、
hold は両側とも停止可能な場合だけ付けます。片側でも読み途中なら元の hold を保持します。
表と集計は側ごとの提案を示します。

再採点表は `box id own state ply reach branch branch_ply failing boost class old_priority new_priority old_hold new_hold shelved read root group tier rerank_priority copy_of`
の列をタブ区切りで持ち、new_priority・ply・id の昇順です。state は new (`--add` の木)、held、running (読み途中)、queued です。group は更新後の受付行の `group` (無ければ空) です。
tier は当たった段の行の name (段の表が無いか当たらなければ空)、rerank_priority は段を当てる前の priority (再採点と group 揃えの後)、new_priority は段を当てた後の priority です。
copy_of は hold の行で、hold を外さない理由になる写しの `<台>:<id>` です (`--add` の木は台を `add` と書きます)。
標準出力には区分ごとの木の数、priority を上げる (数値を小さくする) / 下げる数とそのうち group でそろえた数、hold を外す / 付ける数を出します。
写しが無ければ hold を外していた受付行があればその数を、段の表があれば段ごとの受付行の数と、hold でないのにどの段にも当たらなかった受付行の数を出します。

#### 段の表 (`--rerank-tiers`)

再採点の結果に、id と区分で決める priority の規則 (段) を当てます。表はタブ区切りで、`#` で始まる行と空行は読み飛ばします。
最初の行は見出し `name match class old_priority priority group` です。

| 列 | 形 | 意味 |
| --- | --- | --- |
| `name` | 空でない文字列 (表の中で重複不可) | 段の名前。再採点表の tier 列に出す |
| `match` | カンマ区切りの id の型 | `*` は任意の文字列で、型は id 全体と照合する。`x58i8*` は接頭辞、`*bridge*` は部分一致、`*` の無い型は id の完全一致 |
| `class` | `A`〜`D` の並び、または `*` | 区分の集合 (`ABC` など)。`own=bw` の行は先後のうち良い方 (A に近い方) の区分で照合する |
| `old_priority` | `lo..hi`・`..hi`・`lo..`、または `*` | 受付の今の priority の範囲 (両端を含む) |
| `priority` | `=N`・`lo..hi`・`..hi`・`lo..`・`keep`・`rerank` | `=N` は N に固定、範囲は再採点の priority をその範囲に収める、`keep` は受付の今の priority のまま、`rerank` は再採点の priority のまま |
| `group` | 空、または group の名前 | 空でなければ受付行の `group` をこの名前に書き換える |

表は上から順に照合し、最初に当たった行だけを使います。どの行にも当たらない受付行は再採点の priority のままです。
段は受付行ごと (台と id ごと) に、hold・group 揃え・読み途中の規則をすべて当てた後に当て、その値で確定します (段の後に group をそろえ直しません)。
hold のまま残る受付行は段を当てず、priority も受付の今の値に戻します。新たに hold を付ける行は hold だけを変えた行になります。`--add` の行にも同じく当てます。
変わらない行を出さない規則は段を当てた後の値で判定します。

次の例では、まとまりごとに読み切る順に並べ直します。データ行の末尾にタブを 1 つ加え、6 列目の `group` を空にします。

```bash
awk 'NR > 2 { $0 = $0 "\t" } { print }' > tiers.tsv <<'TSV'
# 種の id の接頭辞は seed1*,seed2* のように並べる
name	match	class	old_priority	priority	group
as-is	x25k32*,x23top*	*	*	keep
propagation	*bridge*,*refut*,x49br*	*	..8	=2
seed	seed1*,seed2*	ABC	*	=3
seed-d-low	seed1*,seed2*	D	..4	=13
seed-d	seed1*,seed2*	D	*	keep
prepared-line	x57kf*	*	*	=6
small	*	*	..4	=7
small-8	*	*	..8	=9
rest	*	*	*	keep
TSV
```

最後の `rest` のように `keep` の行で受け止めると、段に当たらない木は再採点の priority を使わず受付の値のままになります。
`--rerank-keep-below` を priority の上限 (1000000) より大きくすると、再採点では priority が変わらず、新たな hold も付きません。ただし、段の表を適用する前に、同じ group の hold でない木の priority をその中の最小値にそろえます。

`--group-table` は台ごとに、finished・failed・hold でない木を priority の小さい順 (同点は progress の順) に並べ、
木ごとの残り `max(tree-size, requested) - read` (下限 0) を積み上げて、その台の読める量 (`--boxes` の capacity と同じ) と比べます。
積み上げた後も読める量以内なら full (読み切る見込み)、積み上げる前が読める量未満なら part (途中まで)、それ以外は none (手が付かない) です。
読み途中の木も priority の順に並べるだけで先に置きません。表は `group basis trees held boxes priority_min priority_max full part none remaining`
の列をタブ区切りで持ち、group の昇順です。basis は current (今の受付) と、再採点と一緒のときだけ rerank (再採点の更新行を受け付けた後の priority・hold) の 2 行です。
trees・priority の幅・full/part/none・remaining は hold でない木、held は hold の木の数で、`own=bw` は先後を別の木として数えます。boxes はその group の hold でない木がある台です。
標準出力には basis ごとに group の数と、全部 full・全部 none・混在・全部 hold (hold でない木が無い) の group の数を出します。
`--group-table` だけなら walk 表・元データは要りません。

計画は点検時点の remaining から始め、次の順で作ります。capacity が 0 の台の計画 ratio は無限大です。

1. 足し込みの id を全台の progress で探します。hold false で failed でない台が 1 台ならそこへ、
   2 台以上ならエラーです。0 台なら、その id のある全台へ送り、hold は保持します。
   どこにもなければ `drop-update` にします。送り先の最後の受付行の game・memo だけを置き換え、
   載せ替えた行の合法性を受付と同じ検査で確認し、不正なら送り先の台と id を含むエラーにします。
   hold false の台の見込み量に update-size を id ごとに 1 回加えます。同じ id の足し込みは最後の game・memo を使います。
   failed が無い progress は false として読みます。
serve は priority の小さい順に読むので、木が締めまでに読めるかは、その台の「その木の priority 以下の見込み量」(以下、帯の量) で決まります。
台に入るか・移せるかの判定は、台全体の remaining ではなく帯の量で行います。

2. 上限を超える台を名前順に点検します。未着手の木を reach-low 優先、priority の大きい順、
   同点は id の逆順に見ます。reach-low は元の台で hold にします。それ以外は、その台での帯の量が
   読める量 × max-ratio 以内の木は動かしません (後ろの木を外せば読めるため)。超える木は、移した後に
   移し先での帯の量 + 木の量が上限以内となる他の台のうち、その比が最小の台へ移します。同点は台の名前順です。
   同じ id を受付または計画に既に持つ台は、既存の木を置き換えてしまうため移動先から除きます (hold を含む)。
   元の行は hold true、移し先は hold false にし、定義を変えず世代を増やしません。
   移し先には、移動元の台へ実際に送った最後の足し込みの game・memo も反映します。
   移し先は、後述の移し先の上限も満たす台に限ります。
   移せなければ priority 100 以上は hold、100 未満は動かさず `keep-over` にします。
   元の台が上限以内になったら止めます。hold・移動では、初期の remaining と同じく木ごとの
   `max(tree-size, requested) - read` (下限 0) と、移動元の台に足し込み済みの update-size 分の見込み量を引き、移し先に同量を足します。
   bw は両側とも未着手の場合だけ対象にし、側ごとに求めた見込み量を一緒に扱います。
3. `--balance-priority P --balance-hours H` があれば、P 以下の帯の読み終わり時間 (P 以下の見込み量 / 台の速さ) が H を超える台を
   名前順に見て、P 以下の未着手の木 (reach-low を除く) を priority の大きい順 (同点は id の逆順) に、読み終わり時間が H 以下に収まる他の台へ移します
   (`balance`、理由 `band-hours`)。移し先はその木の帯の量でも上限以内で、移した後の読み終わり時間が最小の台です (同点は名前順)。
   移し先の条件 (同じ id、条件ラベル、同じ根、移し先の上限) と見込み量の扱いは 2 と同じです。元の台の読み終わり時間が H 以下になったら止めます。
4. 新規行を priority の小さい順 (同点はファイルの指定順・行順) に割り振ります。
   追加後に帯の量 + 木の量が上限以内となる台のうち、その比が最小の台、同点は名前順です。
   入る台がなければ、条件を満たす台のうち現在の ratio 最小の台へ hold true で置き (`add-hold`)、
   見込み量は増やしません。hold=true の入力行も同じ台へ hold のまま置きます (`add-hold`、理由 `input-hold`)。受付済みの id や新規行どうしの id の重複はエラーです。
5. 移し込みや新規行で後ろへ押し出された木は動かし直しません。計画の後でも帯の量が上限を超える hold でない未着手の木
   (受付の木・移し込んだ木・新規行。`keep-over` を記録した木を除く) を `over` (理由 `band-over`) として記録します。
   priority 100 以上でも hold にはしません (serve は priority の小さい順に読むので、急ぎの木の妨げにならない)。
   これらは締めまでに読み切れない見込みなので、次の点検で priority・置き場を見直してください。

move・balance の移し先の上限は次の 2 つです。帯の量の判定は移した木の priority 以下しか見ないため、
priority の大きい木から順に移すと、移し先の台全体があふれたり、同じ priority の木が 1 台に集まったりすることを防ぎます。

- 移した後の移し先の台全体の残り/読める量が `--move-max-ratio` 以下。判定は移す時点の量で行います。
  移せずに `keep-over` になりかけた木は、全台を一巡して各台が自分の木を外した後に、もう一度だけ移し先を探します。
  `hold-over` にした木もその後で同じ条件の移し先を探し、見つかれば `move` を記録して移します (元の台では hold のまま)。
- 移した木の priority を含む帯とそれより上の帯 (`--bands` の区切り) のそれぞれで、移した後の移し先の読み終わり時間
  (`<prefix>_bands.tsv` の after_hours と同じく、帯の上端以下の見込み量 / 台の速さ) が、移す前の全台の同じ帯の
  読み終わり時間 (before_hours) の最大 × `--move-band-factor` 以下。速さ 0 の台は最大に含めません。

帯の量が収まる木は動かさないので、計画の後も台全体の ratio (標準出力の「計画 残り/読める量」) が max-ratio を超えることがあります。
締めまでに読めるかは `<prefix>_bands.tsv` の after_hours と cutoff_hours、`over` の行で確かめます。

「同じ根」は root・roots のいずれかの局面が手数を除いて一致し、id が違うことです。
移動の重複判定は全台の受付 (hold を含む) で調べます。新規行は移動後の配置に合わせて割り振ります。移動は、元と同じ条件ラベルの台へ、
または同じ根の別 id が一つもない場合に限り別のラベルの台へ行います。
新規行の条件ラベルは、台ごと・id ごとに計画行があればその行 (hold を含む)、なければ受付行を使い、
その最終状態の hold false の行だけから根ごとに集めます。移動元や保留にした木のラベルは残さず、
`add-hold` の行もラベルを追加しません。
ラベルが 1 種類の根は同じラベルの台に置き、既に複数種類ある根やラベルのない根は条件で縛りません。
hold false で追加した新規行のラベルは後続の割り振りに反映します。
root・roots のすべての根の条件を満たす台がなければエラーです。
止めた台をこの照合から外す場合は、その台を `--box` に渡さないでください。

`<prefix>_plan.tsv` の列は `action / id / own / priority / from / to / reason` です。
action は `update`・`update-held`・`drop-update`・`hold-low`・`move`・`hold-over`・`keep-over`・`balance`・`add`・`add-hold`・`over`。
表は判断の順の記録で、同じ id に複数の行があれば後の行が最終です (例: `keep-over` の後に `balance` で移した木)。

`<prefix>_bands.tsv` は台ごと・帯ごとに `box / priority_lo / priority_hi / before_remaining / before_hours / after_remaining / after_hours / cutoff_hours`
の列を持ちます。帯は `--bands` の上端で区切り (既定 `9,26,60,120` で 0〜9・10〜26・27〜60・61〜120・121〜)、最後の帯の priority_hi は空です。
remaining はその帯の見込み量、hours はその帯の上端以下の見込み量の合計を台の速さで割った読み終わり時間 (速さ 0 で量があれば inf)、
before は点検時点、after は計画の後、cutoff_hours は締めまでの時間です。
台ごとの積み荷はこの順で生成し、同じ id が再び出たら後の行だけを残します。
行の無い台の JSONL は作りません。出力 dir は必要に応じて作り、既存の `<prefix>_*.jsonl`・`<prefix>_plan.tsv`・`<prefix>_bands.tsv` があれば
エラーにして上書きしません。標準出力には各台の計画 ratio の前後を表示します。
計画は写しを前提とするため、投入前に受付・進捗の変化を確認してください。

速さ・重み・下限には有限の非負数を指定します。`--walk-table` を省くと到達の重みは無く、
主根で手順のある木は not-reached または path-mismatch になります。表の `side` 列があれば指定した側の行だけを読みます。
表の各行の `moves` を合法性を確認しながら指し直し、開始局面・途中・止まりの局面に `weight` を足します。
同じ行で同じ局面を再訪しても、その行の重みは 1 回だけ足します。異なる行の重みは加算します。
walk の表は同じ手数・同じ局面への合流をまとめ、`moves` には最初の手順だけを残します。
そのため、途中の局面の重みは目安です (合流で別の手順に載った重みは入らず、代表の手順に載った合流後の重みは入るので、少なくも多くも出ます)。同じ own の `own` の行の止まり (`key`) で、どの行でも途中の局面になっていない根だけを reach-low にし、それ以外 (rare などの止まり、途中の局面) は
重みが下限未満でも reach-partial にします。
`stop=out` の止まりは「外部定跡の外の出口」として別に重みを加算します。

未着手は、finished でも hold でもなく、read が 0 で、どの worker の key もその木の
`root`・`roots` の局面でない木です。局面の比較では SFEN の手数を除きます。
`--table` は `box / id / own / priority / root / class / reach_weight / dup_of` の順です。
追加の根がある木は根ごとに行を出します。`own=bw` の受付は serve と同じく b・w を別々に点検します。

| class | 判定 |
| --- | --- |
| extra-root | `roots` の追加の根。memo の手順による判定は `root` だけに行う |
| seed | memo に `moves=` がない。到達の重みで測らない |
| path-mismatch | memo の手順が非合法、または指し終えた局面が根と違う |
| beyond-out | 正しい memo の手順が、同じ own の walk の out の出口を通る。最初に通った出口の重みを引き継ぐ |
| reach-high | 同じ own の表で根の到達の重みが下限以上 |
| reach-low | 同じ own の表の `own` の行の止まりで、どの行でも途中の局面になっていない根 (重みが確定する) で、到達の重みが下限未満 |
| reach-partial | 到達の重みが下限未満だが確定しない根 (途中の局面、rare などの止まり、途中でも通る止まり) |
| not-reached | 正しい memo の手順があり、出口も根の到達の重みもない |

memo は語の途中 (`start_moves=` など) の `moves=` を除き、`moves=` の後の空白区切りの USI 手順を使い、`;`・`；`・`,`・改行や次の `名前=値`
で終えます。手順の不一致は出口や到達の重みより先に判定します。
`reach_weight` は reach-partial でも算出した値をそのまま示し、extra-root・seed・not-reached・path-mismatch では空欄です。
`dup_of` は同じ根・同じ own を持つ別の台または別 id を `台:id` のカンマ区切りで最大 8 件示し、`;total=N` を付けます。
N は自分を除いた重複の本数です。重複がなければ空欄です。
相手の木は未着手に限らず、finished でも hold でもなければ重複として数えます。

`--boxes` は `box / workers / rate / hours / capacity / remaining / ratio / unstarted` の順です。
`rate` は台全体の局面/時、`capacity = rate × hours`、`remaining` は finished でも hold でもない
各木の `max(tree_size, requested) − read` (負なら 0) の和です。
progress の failed の木も、他の条件を満たせば残りと未着手に数えます。
`ratio = remaining / capacity` で、1 を超えると見積もった量を締めまでに読み切れません。
読める量が 0 で残りがあれば `inf`、両方 0 なら 0 とします。重複の分は残りから引きません。
標準出力にも台ごとの割合と class ごとの本数を出します。複数根の木が異なる class に入る場合は、
それぞれの class に 1 本ずつ数えます。

`--hold-out` には `<prefix>_<NAME>.jsonl` を各台について作ります (候補が無ければ空ファイル)。
既定では reach-low だけを対象にし、最後の受付行の JSON の `hold` だけを true にします。
複数根の木はすべての根、`own=bw` の木は両側が未着手で対象 class に入る場合だけ出力します。
extra-root・seed・beyond-out・not-reached・reach-high・reach-partial・path-mismatch は既定では保留にしません。
今の main から辿れなくなったことだけを理由に、読む価値が低いと判断しないためです。
出力先は台の dir の外に置いてください。入力と同じファイルや出力先どうしの重複はエラーです。
既存の出力ファイルは上書きします。`--hold-out` の前回のファイルは削除しません
(出力と同じ名前のファイルは上書きします)。出した hold 候補を受付に積む操作は、このコマンドでは行いません。

### 並列数・停止・監視

- `<state>/workers` の整数を書き換えて並列数を変更します。初回の既定16。既存の workers ファイルがあれば再起動時も `--workers` より優先します。不正な内容の通知は内容または mtime が変わるまで1回です。減らすと余った worker は読みかけを台帳へ保存してから終了します。0は全 worker の drain で、serve は常駐を続けます。数を戻すと再開します。
- `<state>/stop` を作ると読みかけを保存して serve を終了します。再開前に stop を除き、同じコマンドを実行します。kill 後も、保存済みの読みから木の回を再構築します。台帳の改行の無い末尾だけは切り捨てます。
- 木が全て完了しても `IDLE` で受付を続けます。プロセスの `STATUS` は `<状態> <run_id>` の 1 行です (人が見るためのもので、wait は使いません)。
- `--stall-secs` (既定600) の間 info の nodes / depth のどちらも増えなければ `ALERT` に書きます。`info string` や同じ値の繰り返しでは時計を戻しません。既定では探索を止めません。
- worker の初回起動・再生成では、engine と全ファイル型 USI option (`EvalFile` / `EvalDir`・係数・明示 SPSA ファイルなど)、暗黙の `spsa.params` の有無・内容を開始時の SHA-256 と照合します。起動前、USI 初期化後、初回 `usinewgame` / `isready` 後に検査し、不一致や読取り不能は局面の失敗として再試行せず、ALERT を記録して serve 全体を非0で停止します。その worker の読みは journal に追記しません。原因を解消し、元と同じ内容で再開してください。fingerprint・journal・checkpoint の形式は変わりません。
- serve 稼働中の engine・モデル・パラメータは不変に保ってください。照合は worker 起動時のみで、大きなモデルにも全内容の読取りコストが発生します。ファイルシステムを排他ロックする仕組みではないため、検査の間だけ書き換えて元へ戻す競合や、検査後・稼働中の書換えとエンジン側の遅延読取りを完全には検出できません。内容を変更する場合は serve を終了し、新条件の state を使ってください。
- 固まった worker を明示的に作り直すには `<state>/restart/<worker番号>` を作ります。受付時点でその worker が読んでいる局面を列に戻します。対象の読みが無い番号は ALERT して制御ファイルを消します。明示 restart は自動再起動の上限に数えません。エンジン切断は自動で作り直します。`--max-restarts` (既定3) を超える同一局面の失敗、または再現する読みの検査エラーでは、その局面を待つ木だけを FAIL にして ALERT し、他の木の処理を続けます。serve の MultiPV は1行以上かつ指定数以下を受理し、各手の合法性と重複が無いことを検査します。根の不成省略などで指定数より少なくても受理します。0行の場合は合法手の有無によらず `bestmove resign` / `bestmove win` を受理し、展開しない葉として保存します。1位が `win` の1行だけで `bestmove win` が返る場合も、0行の宣言勝ちと同じ葉として扱います。合法手数や根の候補数から行数は推測しません。
- state の lock と journal 自体の lock を終了まで保持します (Windows でもデータの範囲は lock しないので、serve の実行中に journal を読めます)。別 state でも同じ journal の同時使用はできません。`--imported-journal` のファイルも同じです。木の出力は出力の根の `serve.lock` で別の serve や replay から保護します。`--journal` を省略すると `<state>/journal.jsonl` を使います。

journal、state dir とその管理ファイル (キュー・lock・チェックポイント・状態のファイルなど) がシンボリックリンクなら、リンク先の有無によらず拒否します。親 dir の途中のリンクと未作成部分の `..` は解決して比較します。journal と state の管理パスの衝突も拒否します。replay では、木の出力 dir（配下の生成物全体）と journal・state・paths.tsv・定義ファイルの衝突を拒否します。

プロセスの `STATUS` は `RUNNING / IDLE / STOPPED / FAIL`。木の出力先の `STATUS` は `QUEUED / RUNNING / HELD / STOPPED / DONE / NOT_READY / FAIL / SUPERSEDED` です。プロセスの STOPPED は workers=0 または stop 指示で読みかけの保存が終わった状態で、待ち列が残っていても使います。木の QUEUED はまだ読み始めていない待機、RUNNING は読み始めた未完了の木、STOPPED は停止指示によりその木の実行中の読みが無くなった状態です。`progress.json` に木 (id・手番・世代・priority・hold) の回・読み済み数・要求数・列の長さと、worker の局面・経過秒・nodes / depth を記録します。`ALERT` は日時付きの追記です。キューの読み取りと出力先の用意の失敗は、内容が変わるまで 1 回通知して次の周回でやり直します。STATUS は内容が変わった場合だけ書きます。終了した木（DONE / NOT_READY / FAIL）の出力 dir を削除しても再作成しません。STATUS・progress.json・ALERT の書き込み失敗は標準エラーへ報告して次の周期で再試行します（終了した木の出力 dir が残っている場合）。journal と成果物の書き込み失敗はエラーとして扱います。

### 読みがまだ無い局面の書き出し (`--pending-secs`)

`serve --pending-secs <秒>` を付けると、木が要求していて読みがまだ無い局面を、指定した秒数ごとに `<state>/pending.jsonl` へ書き出します (内容が変わったときだけ、原子的に置き換えます)。既定では書きません。1 行が 1 局面の JSON です。

```jsonl
{"id":"p12_w","own":"w","generation":1,"priority":100,"level":3,"root":"sfen ln1gkgsnl/1r1s3b1/p1pppp1pp/6p2/1p7/2P4P1/PP1PPPP1P/1B5R1/LNSGKGSNL b - 7","running":false}
```

| 項目 | 内容 |
|---|---|
| `id`・`own`・`generation`・`priority` | 局面を要求している木。複数の木が同じ局面を要求していれば、木ごとに 1 行ずつ出す |
| `level` | その木での段 |
| `root` | 局面。`tree enqueue` の `root`・`roots` にそのまま渡せる形 (`sfen <盤> <手番> <持駒> <手数>`) |
| `running` | この serve の worker がその局面を今読んでいれば真。読みの条件と種類は見ないので、先読みの worker が読んでいる局面や、`require_condition` の木の行で別の条件の読みが走っている局面でも真になる |

行は受付順の木ごとに、その木が読む順 (段、局面キー) で並びます。保留の木、終わった木、台帳に読みがある局面、失敗として確定した局面は出しません。先読み (`--prefetch`・`--speculate-at`) の対象は含みません。

大きな木を複数の serve で読むときに使えます。別の serve に、列の後ろ側の局面を `roots` に持つ `depth` 0 の行 (`roots` は `root` と同じ手番に限るので、手番ごとに行を分ける) を積み、読んだ台帳を[受付 dir](#動かしたまま別の台帳を取り込む) から取り込ませると、元の木はその局面をエンジンで読まずに進みます。元の木が `opts.multipv`・`opts.nodes`・`require_condition` を持つなら、手伝う行にも同じ値を書いてください。

ファイルに時刻は入りません。serve が止まると更新されないので、鮮度は `STATUS`・`progress.json` の更新時刻で確かめてください。`--pending-secs` を付けずに起動すると、前の起動が残したファイルを消します。行数は未読の要求局面の数に比例します (段 0 の大きな木では数十万行)。書き出しは一時ファイルへ流すので全文をメモリに持ちませんが、周期ごとに全部の行を作り直し、その間 serve は読みの配りを進めません。間隔はその大きさに合わせて決めてください。書けなかったときは標準エラーに出して読みを続け、次の周期でやり直します。

### 動かしたまま別の台帳を取り込む

serve が作る `<state>/import/` に、`tree import-journal --from-journal` で読める台帳の複製を置けます。書き込み中のファイルを受け付けないよう、同じ dir の別の拡張子で書き終えてから、一意な名前の `*.jsonl` に rename してください。公開後は変更しません。

```bash
cp /path/to/combined-journal.jsonl /path/to/state/import/hourly-001.tmp
mv /path/to/state/import/hourly-001.tmp /path/to/state/import/hourly-001.jsonl
```

`.jsonl` 以外は読みません。ファイル名順に 1 本ずつ検査し、エンジン・モデル・SPSA パラメータ・nodes・MultiPV・Hash・千日手の値などの違いにかかわらず、すべての条件の行を元の条件のまま取り込みます。`serve --accept-fingerprint <FP>` は互換性のため受け付けますが、動作を変えない非推奨の指定です (FP は 64 桁の小文字の 16 進数)。各行の指紋や読みの検査に失敗した行と、取り込み元の同じ指紋・同じ局面の先の行と値が食い違う行は飛ばします。JSON の形式不正・台帳の版の不一致・空ファイルは、ファイル全体を追記せずに拒否します。改行で終わらない末尾の行は `import-journal` と同じく無視し、状態の `ignored_tail` に記録します。

検査は別スレッドでストリーミングし、`import/` 内の一時ファイルを使います。局面・値の短いハッシュと入力の行番号を、局面のハッシュで分けたバケットに書き出します。初期分割数は入力サイズから決め、1 バケットが 262,144 局面を超えた場合は再分割するため、重複検査の表は入力行数によらず約 64 MiB 以下に収まります。先読みの印もディスク上で最初の行へ集約します。追記には入力順の一時台帳を使い、同じ値の重複は追記せず、元の行数で件数と食い違い一覧を記録します。一時ディスクには対象行のコピーに加え、1 行あたり 42 バイトの検査情報が必要で、再分割中は該当バケット分がさらに必要です (取り込み先の台帳を保持するメモリは別です)。全体の検査後、worker の完了回収と木の進行・読みの割り当ての間に追記します。1 周回で最大 1024 行を読み、読み取りが 5ms に達した場合もそこで区切ります。その周回の行をまとめて追記し、最後に 1 回だけ `sync_data` します。検査・書き込み・同期に要する時間はこの 5ms に加わるため、周回全体の所要時間の上限ではありません。追記した局面を要求している木の先読みだけを再計算し、待っていた木をエンジンで読まずに進めます。

取り込み先に同じ指紋・同じ局面がある場合、同じ値なら飛ばし、異なる値なら `keep-existing` と同じく先の値を残します。既に worker が同じ条件で読んでいる場合も、先に台帳へ入った方を残し、後から完了した worker の結果は追記せずに数え、台帳と値が異なる場合は `ALERT` に記録します。取り込み元の先読みの印は、新しく追記する局面と、取り込み先に同じ条件・同じ値がある局面に引き継ぎます。同じ指紋・同じ局面が複数行ある場合、後の行にだけ印があっても引き継ぎます。別の条件の行には印を移しません。

#### 取り込んだ行を別のファイルに書く (`--imported-journal`)

`serve --imported-journal <PATH>` を付けると、受付 dir から取り込んだ行を `--journal` ではなく `<PATH>` に追記します。`--journal` にはその serve のエンジンが読んだ行 (`provenance = "engine"`) だけが入ります。複数の台で台帳を回し合うとき、各台の `--journal` の続きを集めるだけで、その台が読んだ行だけを重複なく集められます。

- 起動時は `--journal`、`<PATH>` の順に両方を読み、読みの選び方は 1 本の台帳のときと同じです。両方に同じ条件・同じ局面の値の違う行があれば `--journal` の行を残し、`journal_skipped` の `conflicting` に数えます。
- `<PATH>` も台帳と同じ形式で、終了まで lock を保持し、末尾の書きかけの行は起動時に切り詰めます。ファイルが無ければ作りますが、親 dir は先に作っておきます (起動時に無ければ拒否。serve が作る state・出力の根・`--journal` の dir も、初回の起動の前に作っておきます)。`--journal` と同じ場所、state の管理パスと重なる場所、出力の根や `--trace-dir` がそれと同じかその中にある場所、受け付け済みの木の出力先と重なる場所、シンボリックリンクは拒否します。
- 再開のたびに同じ `<PATH>` を指定してください。省くと取り込んだ行を読まずに起動し、その局面をエンジンで読み直します。受付 dir に残っていたファイルの行も `--journal` に入ります。指定なしで動かしていた state に後から付けてもかまいません (それまでに取り込んだ行は `--journal` に残ります)。
- 取り込みより後に同じ条件で読み終えた worker の結果は、どちらのファイルにも追記しません (`discarded_worker`)。
- `tree replay`・`tree register` など台帳を 1 本だけ受け取るコマンドに渡すときは、`tree import-journal --from-journal` で 2 本を 1 本の台帳にまとめてください。`tree status --journal` には `--journal` 側を渡します (速さはエンジンが読んだ行から求めます)。

完了したファイルは `import/done/<名前>.jsonl` へ移り、食い違いは `import/done/<名前>.jsonl.conflicts.tsv` に書きます (列とエスケープは `import-journal` と同じ、0 件ならヘッダだけ)。異常終了で `done/` に残った一覧の一時ファイル (`.tmp*`) は再開には使わず、serve 停止中に削除できます。失敗したファイルは `import/failed/` に移り、理由を `ALERT` と `targets.status.json` の `import.reason` に出して次のファイルへ進みます。

ログと `targets.status.json` の `import` に、最新ファイルの状態と `counts` (`appended`: 追記、`skipped_same`: 同じ値、`conflicts`: 取り込み先との食い違い、`skipped_invalid`: 不正な行、`skipped_conflicting`: 取り込み元内の値の衝突、`skipped_condition`: 互換用、常に 0) を出します。件数は入力の行ごとです。`discarded_worker` は起動中に後着結果を捨てた累計です。中断時は受付に残ったファイルを次の起動で検査し直し、追記済みの行は飛ばします。処理済みファイルを再投入しても同じ値の読みは増えません。再開時の件数は再処理した時点の値になります。先読みの読み・使用・未使用の統計には、取り込み元で先読みの印が付いた局面も含まれます。`speculated` の集計には、先読み worker が完了したものの台帳への追記を見送った後着結果も含まれます。

### 空いた worker での先読み

`tree serve --prefetch` は、本来の要求を配り終えた空き worker で、次の回の伸ばし直しを予測して読みます。既定では無効です。こちらの手番で依存する先がすべて読み済みで、循環を含まない局面を対象にし、本体とは別の影の木で不足と手数を求めます。本来の要求と同じキーは重複して配らず、本来の需要に変わった先読みは横取りの対象から外します。

進みは `max(go からの経過秒 / 見込み秒, 観測 nodes / nodes 上限)` です。見込みには読み終えた直近 50 件の 1 ノードあたりの秒数 (`sec / nodes_limit`) の中央値に、そのジョブの nodes 上限を掛けた秒数を使い、10 件未満なら横取りしません。起動時は台帳の追記順で復元し、他の台帳から import した読みは除きます。進みが最小の先読みから止め、同じなら priority の低い木を選びます。`--prefetch-workers` を小さくすることで無駄を抑えられますが、線以上に進んだ読みが worker を占めて本来の要求を待たせる場合があります。

横取り、需要の消滅、`stop`、workers の減少では USI `stop` を送り、応答を捨ててエンジンを再利用します。停止要求後、送信前に処理する受信行は最大 256 行とし、その間に受け取った bestmove は完了として扱います。応答の期限は送信から絶対の 10 秒で、info が続いても延長しません。期限切れ・EOF・送信失敗は異常としてエンジンを捨てます。先読みの異常は本来の失敗と分け、局面ごとに 2 回で先読みから外します。本来の要求としては改めて読めます。制御ファイルの RESTART はエンジンを捨てる指示です。

`stop` では先読みだけの読みかけを止め、本来の需要がある読みは完了を待ちます。workers の減少では退役する worker と先読み上限を超える分を止めます。先読みとして開始した読みは、hold・世代変更・終了などで需要を失うと止めますが、別の木の有効な需要が残れば続けます。本来の要求として開始した読みは、需要を失っても完了を待ちます。周回の残予算が影 1 本の上限に満たなければ、その木は次の周回の先頭で再構築します。影の再構築が上限で後回しになった間は古い候補の需要を保ち、新しくは配りません。

先読みは木の `running` と STATUS には含めません。プロセスは workers=0 で読みかけがなければ STOPPED、本来の要求・読みかけまたは配れる先読みがあれば RUNNING、それ以外は IDLE です。先読み有効時の `progress.json` の `queued` は `{ "normal": 件数, "prefetch": 件数 }` になります。`prefetch` に `queued`・`running`・理由ごとの `stopped`・停止時の進み (時間の見込みと nodes の比の大きい方、異常時は観測 nodes の比) の合計 `discarded`・先読み済み `read`・利用済み `used`・未利用 `unused` を出します。`stopped`・`discarded` は先読みとして開始した読みだけを数え、本来の読みへの RESTART は含めません。`stopped` のキーは `preempt` / `no_demand` / `stop` / `workers` / `restart` です。更新は先読みの有無によらず 1 秒ごと、またはプロセスの状態が変わったときです。先読み無効時の形式は変えません。

台帳の Record に `prefetch: true` を保存します。読みそのものと読み条件は変えず、古い台帳も読めます。`tree import-journal` も印を引き継ぎます。先読み済みの集合は台帳から復元し、利用したキーの集合・停止理由ごとの件数・捨てた量は state の `prefetch_stats.json` に原子的に保存して再開時に読み直します。利用は木の level に入った時点で数え、木を縮めた後や世代変更後も残します。未利用数は後から利用されると減ります。外れの読みは台帳に残るため、台帳の容量と読込み費用は増えます。

木の結果が同じという保証は、同じ定義・同じ局面に同じ読みを使った replay と再開の比較に限ります。実エンジンでは、異なる手数で読んだ結果を先に台帳へ確定させることがあります。予測後に段が浅く見つかる、先が伸ばし直される、別の枝と合流して伝播値が変わることが外れの要因です。

#### 読みかけの局面の子の先読み

`--speculate-at` は `--prefetch` と一緒に指定します。本読みの観測ノード数が「ノード数の上限 × 指定した割合」を切り上げた整数以上で、MultiPV の組が揃っていれば、その局面を待つ木の子を先読み候補にします。上限が 100 万ノードで割合が `0.25` なら、25 万ノードちょうどでノード数の条件を満たします。候補には、bound 付きの行を除いて MultiPV 番号が 1 から指定数まで揃った最後の組の手を使います。短い読みは対象外です。木は段ごとに親の読みを待つので、段数の多い木では直列の待ちが縮みます。

- 候補は、木で読み終えていない段 `depth + extend` 未満の局面の子です。`depth` 未満では途中の MultiPV の全部の手と実戦の手、延長区間では途中の1位だけを使います。根以外で途中の 1 位の値の絶対値が木の `stop` 以上なら挙げません (木もその先を伸ばさないため)。合法手が MultiPV の数より少ない局面などで組が揃わなければ出しません。
- 挙げた子も辿ります。途中の上位の手があればその全部の手で、台帳の読みがあれば木と同じ規則 (自分の手番は 1 位、相手の手番は上位 `opp_n` 手、どちらも実戦の手を足す。`stop` 以上は辿らない) で辿ります。`depth` 以降は途中の読みも台帳の読みも1位だけを使い、実戦の手は足さず、最大 `depth + extend` まで辿ります。合流した局面は浅い段のものを使います。木にすでにある局面・読み済みの局面は挙げません。1 本の木で 1 回に辿る局面は 5,000 までで、浅い段から打ち切ります。
- 途中の上位の手は 1 つの局面で最初の 1 回だけ使います (RESTART などの読み直しでは出し直しません)。読み終えると台帳の読みに替わります。止められて、どの木の局面・候補でもなくなった局面の分は捨てます。途中の手と値は台帳に残しません (`--trace-dir` には残ります)。
- 途中の上位手のヒントは、木と同じ MultiPV の読みからだけ使います。
- 候補は伸ばし直しの予測と同じ列に並び、`--prefetch-workers` の上限と横取りの規則も同じです。親を読み終えて外れと分かった子は、読み始めていなければ列から外し、読み始めていれば読み終えて台帳に残します。伸ばし直しの予測で始めた読みが後から候補になった場合も同じです。木の終了・hold・世代替えで需要を失ったときは、既存の先読みと同じく止めます。
- `--speculate-priority 優先度` (`--speculate-at` と一緒に指定) を付けると、キューの `priority` がこの値以下の木の候補は、それより `priority` の大きい木の本来の読みより先に配ります (同じ `priority` では本来の読みが先)。worker を空けずに、判断を急ぐ木の段の待ちだけを縮めるためのものです。その読みは、それより `priority` の大きい本来の読みには横取りされません。`priority` が同じか小さい本来の読みには、普通の先読みを先に止めたうえで、足りない分だけ普通の先読みと同じ規則で譲ります。同じ局面を優先しない木も求めていても、順と横取りに使う `priority` は優先する木のものです。親を読み終えて外れと分かった子は優先を外し、普通の先読みとして横取りの規則に従います。`--prefetch-workers` の上限を超えた分は、優先しない先読みから止めます (workers を減らしたときは、退く番号の worker の読みを種類によらず止めます)。外れの読みの分、`priority` の大きい木は遅れます。`progress.json` の `speculate.urgent` は、この優先で読んでいる worker の数です。
- `progress.json` の `speculate` に、途中の上位の手を出した局面の数 `sources`・本来の需要になっていない読みかけ `running`・読み終えた子 `read`・そのうち木の局面になった `used`・未利用 `unused` を出します。`sources` と `read` は `prefetch_stats.json` の `speculation_sources`・`speculated` に保存し、再開時に読み直します。台帳の Record は `prefetch: true` で、先読みの集計 (`prefetch` の `read` / `used` / `unused`) にも含みます。
- 読み条件の指紋は変わりません。

### 探索の記録

`--trace-dir <dir>` を付けると、読みごとに `go` から `bestmove` までの info 行を `<dir>/<run_id>.jsonl` に追記します (`run_id` は `targets.status.json` と同じ起動ごとの id)。既定では記録しません。読み条件の指紋にも state にも入らないので、同じ state と台帳のまま起動ごとに付け外しや dir の変更ができます。台帳・木の処理・出力には影響しません。trace-dir が state dir・出力の根・台帳と同じかその中にあるとき (state の `stop` や `restart/` を指示として読んでしまう)、または trace-dir 自体がシンボリックリンクのときは起動を拒否します。dir とファイルは最初の記録を書くときに作ります。1 読みあたりの大きさは info 行の数に比例し、深さ 40・MultiPV 3 で 20〜30 KB 程度です。メモリに持つのは各 worker の読みかけ 1 局面分だけで、1 回の探索の行が合計 4 MiB を超えたら、その探索の行を捨てて以後は集めず、ALERT に書いてその探索の記録を出しません (台帳の読みは変わりません)。

1 行が 1 回の探索で、次の JSON オブジェクトです。

| 項目 | 内容 |
|---|---|
| `key` | 手数を除く SFEN の 3 フィールド (台帳の `reading.key` と同じ) |
| `ply` | `position sfen` に渡した手数 |
| `fingerprint` | 読み条件の指紋 (台帳の `settings.fingerprint` と同じ) |
| `worker` | worker 番号 |
| `started` / `finished` | `go` を送った時刻 / `bestmove` を受けた時刻 (RFC 3339、UTC) |
| `bestmove` | `bestmove` の手 |
| `lines` | `go` の後に受けた `info` で始まる行を、受けた順にそのまま並べた配列。台帳の読みを作るときに見る行と同じで、`info string` と bound 付きの行も含む |

- 記録するのは、検査を通って台帳に追記した探索だけです。drain (`workers` を減らす・0 にする) と `stop` は読みかけを読み終えるので記録します。途中で終わった探索 (明示 restart、engine の終了・切断、読みの検査失敗、serve のエラー終了) は記録しません。台帳にある局面は探索しないので記録はありません。台帳への追記の直後にプロセスが落ちると、台帳にあって記録に無い読みが残ることがあります。
- 書き込みは 1 行を 1 回で追記します。書けないとき (dir を作れない、ディスクの空き不足など) は、書けるようになるまで ALERT に 1 回だけ書き、読みは続けます。次の記録のときに dir とファイルを開き直し、書けなかった読みの記録は書き直しません。探索の記録は読みの結果に使わないので、記録のために高価な読みを止めません。
- 読む側は空行と JSON として読めない行を読み飛ばしてください。落ちたときの末尾の書きかけの行と、書き込み失敗で途中まで書いた行がこれに当たります (失敗の次の行は改行から書くので、後の行は壊れません)。

`lines` からは次の規則で MultiPV を組み立てます。対象は ` pv ` と ` score ` を含み、`lowerbound` / `upperbound` の語を含まない行です。番号は `multipv` の値 (無い行は 1)、手は `pv` の次の語、深さは `depth` の値、値は `score cp n` なら n、`score mate n` なら符号付き `30000 - |n|` です。

- 台帳の読みの再現: 対象の行のうち、番号ごとに最後の行を番号順に並べます。`nodes` では絞りません。engine は nodes 上限を少し超えてから止まるので、最後の行の `nodes` は上限を超えることがあります。
- N ノード時点の読み (近似): 上の対象のうち `nodes` が N 以下の行に限って、番号ごとに最後の行を取ります。info 行は反復深化の 1 反復ごと (MultiPV では番号ごと) に出るので、N で止めた探索そのものではなく、N までに終わった最後の反復の結果です。`nodes` の無い行はこの比較に使えないので除きます。

### 台帳の読みの止め方

ノード数で止めた読みの条件では、JSON に止め方を書きません。時間で止めた条件には `"stop":"time"` を書き、条件のノード上限を省きます。時間条件の読みには実測の `nodes` が必須で、時間上限を指定した回だけ `time_limit_ms` を記録します。時間上限と停止時刻は指紋に含めません。同じ条件・局面で値が違う時間読みも保持します。木の標準条件を優先し、それが無ければノード条件は上限、時間条件は実測ノード数で比べます。先読みの進みと速度統計にはノード条件を使います。

### 台帳からの再生

**`tree replay` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--journal PATH` | 必須 | 読みの台帳（JSON Lines） |
| `--tree PATH` | 必須 | 再生する木の定義（TOML） |
| `--fingerprint VALUE` | — | 優先する読み条件の指紋。CLI の指定が TOML の `fingerprint` に優先する。CLI で指定した指紋が台帳に無ければエラー。優先指定が無い場合や、その局面に一致する読みが無い場合の選び方は下記参照 |

```bash
book_mine tree replay --journal /path/to/tree-journal.jsonl --tree /path/to/tree.toml
```

replay の木の定義は TOML です。TOML 内の相対パスは TOML の親 dir から解決します。

```toml
paths = "../../example.paths.tsv"
# paths_sha256 = "..."  # 任意の内容検証
out = "../../example-out"
depth = 6
opp_n = 2
stop = 300
# stop_run = 1  # stop 以上が同じ符号で続いたら止める局面数 (1〜10)
extend = 0 # depth の先を1位だけで延ばす手数
extend_rounds = 1 # 延長区間の伸ばし直し回数 (0〜10)
settle_rounds = 0 # 伝播後の線の追加読み回数 (0〜499)
own = "w"
rounds = 3
extra = ["6b5a"]
# fingerprint = "..."  # 木が優先する読み条件。replay の --fingerprint を指定するとそちらを優先
# draw = 0            # 手順上の循環に付ける手番側の値。USI DrawValue とは別
# draw_black = -70    # 先手番の局面で循環に入る手の値。省くと draw
# draw_white = 70     # 後手番の局面で循環に入る手の値 (後手の利得)。省くと draw
```

paths.tsv はヘッダ無しで `key<TAB>ply<TAB>USIの手順<TAB>メモ`。key は手数を除く SFEN の3フィールドで、同じ根をまとめ、根の手番をそろえます。GAME は各手順の最初の `depth+1` 手を局面別に合わせます。`own` は `b` / `w`。こちらの根の EXTRA は MultiPV 内だけ、相手の根の EXTRA は合法なら採用します。

バイナリの隣に `engine_options.txt` (エンジンが option を固定するファイル) があると、指紋が実際の設定を表さないので開始時にエラーで止まります。
条件の指紋は、engine とファイル型 USI option の内容 SHA-256、全 option、明示 `SPSAParamsFile` が無い場合のバイナリ隣接 `spsa.params` の有無と内容、nodes、MultiPV、局面ごとの初期化・info 解析の版から作ります。

同じ指紋・局面で値が同じ読みは、再取り込みでも追記しません。複数条件を含む同じ台帳を再取り込みしても `appended=0` でサイズは変わりません。ただし、未記録の先読みの印を補う行だけは追記します。

replay は engine を起動せず、serve と同じ木の処理を台帳の読みだけで進めます。不足や ready:false は非0で終了します。出力先と journal・paths.tsv の衝突を検査し、出力先と journal の lock を取る前には既存の出力を変更しません。`--fingerprint` は優先する条件を指定します。その指紋の読みが無い局面では、有効なノード数（ノード条件は上限、時間条件は実測）が最大、同点なら PV 行数が最多、さらに同点なら指紋の文字列が最小の読みを選びます。CLI の指定を省略した場合は TOML の `fingerprint` を優先し、それもなければ局面ごとに同じ規則で選びます。`skip` を使う場合は CLI か TOML で台帳にある本読みの指紋を指定してください。条件の指定が無いときに台帳の任意の条件を木全体へ割り当てることはありません。

台帳はすべての条件の読みを保持し、各行をその行自身の設定で検査します。読みが行自身の設定による検査を通り、設定から再計算した指紋が保存された指紋と一致すれば有効です。指紋の再計算は、ファイル型 option のパスを内容のハッシュに置き換え、版情報を除いた設定ごとに共有します。`engine_version` は参考情報で、版の違いでは行を飛ばしません。条件の代表情報には最初に分かった版を残します。指紋の不一致や読みの不正は `invalid` に数えて飛ばします。同じ指紋・同じ局面で同じ値の重複はまとめ、先の読みを保持します。先の行と値が異なる行は `conflicting` に数えて飛ばし、先の値を残します。飛ばした行は条件や先読みの印を変更しません。元の行はディスク上に残し、指紋別の `invalid`・`conflicting` 件数を標準エラーと serve 起動時の `journal_skipped` に出します。serve 自身の追記では、値の異なる重複を引き続きエラーにします。JSON の形式不正と版の不一致は読み込み時もエラーです。別の指紋の読みは同じ局面でも共存します。条件の設定は台帳内で共有し、保持量は条件と局面の組の数に比例します。改行の無い末尾は回復します。tree 用台帳は版付きで、既存 `expand / run` の台帳とは共用できません。指紋の計算にはモデルのパスではなく内容を使います。

### `tree estimate`: 積む前に台帳から組める局面と次に読む局面を数える

**`tree estimate` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--journal PATH` | 必須 | 読む台帳 (lock を取らず、開いた時点で確定した行だけを読む) |
| `--from PATH` | 必須 | 見積もるキューの行 (JSON Lines、enqueue と同じ形) |
| `--skip-gap CP` | — | 短い読みの上位 2 手の差がこの値以上なら本読みを省く (serve の --skip-gap と同じ)（0 以上） |
| `--skip-nodes N` | `1000000` | 短い読みのノード数 (serve の --skip-nodes と同じ)（1 以上） |
| `--fingerprint VALUE` | — | 読む台の本読みの条件の指紋 (台帳にある条件)。その条件の読みを優先して組む (serve と同じ)。繰り返すと条件ごとに数える。省くと条件を問わずノード数の大きい読みを使う（繰り返し可） |
| `--opp-n N` | `2` | キューの行で opts.opp_n を省いたときの既定（1〜8） |
| `--stop CP` | `300` | キューの行で opts.stop を省いたときの既定（1〜30000） |
| `--stop-run N` | `1` | キューの行で opts.stop_run を省いたときの既定（1〜10） |
| `--rounds N` | `3` | キューの行で opts.rounds を省いたときの既定（0〜10） |
| `--extend N` | `0` | キューの行で opts.extend を省いたときの既定（0〜200） |
| `--extend-rounds N` | `1` | キューの行で opts.extend_rounds を省いたときの既定（0〜10） |
| `--settle-rounds N` | `0` | キューの行で opts.settle_rounds を省いたときの既定（0〜499） |
| `--draw CP` | `0` | キューの行で opts.draw を省いたときの既定（−30000〜30000） |
| `--json` | off | 1 木 1 行の JSON で出す |
| `--memo-dir DIR` | — | 木ごとに判定結果を保存し、次の実行で再利用する。写しの外の専用ディレクトリを指定する |
| `--snapshot-root DIR` | — | 組めた所までの木を `<DIR>/<id>/<own>/<指紋 (省いたときは any)>/` に、読み終わった木と同じ形(`d*.jsonl`・`node_moves.tsv`) で書き、根ごとの main を `snapshot.json` に書く。DIR はこの実行で作るので、無い dir を渡す |
| `--partial-registration` | off | 写しに途中の登録可否と、読み込んだ台帳の範囲・SHA-256 を添える（--snapshot-root が必要） |
| `--journal-bytes N` | — | 台帳の先頭から読むバイト数 (改行の直後まで)（--partial-registration が必要） |
| `--exclude-offsets PATH` | — | 除外する行の先頭バイト位置を昇順に 1 行 1 件で書いたファイル（--partial-registration が必要） |

```bash
book_mine tree estimate --journal /path/to/tree-journal.jsonl --from rows.jsonl --skip-gap 500 \
  --fingerprint <台 A の指紋> --fingerprint <台 B の指紋>
```

キューに積む前の行 (`enqueue` と同じ JSON Lines) を、エンジンを起動せず台帳の読みだけで組み立て、木ごと (`bw` の行は手番ごと) に次を出します。

| 欄 | 意味 |
|---|---|
| 台帳から組める局面 (`reused`) | 止まった時点で台帳の読みで組めた局面の数。短い読みで本読みを省いた局面を含み、唯一手の局面は数えない。本読みのある局面は積んでもエンジンで読み直さない。短い読みで省いた局面は、先の読みがそろった後で省略が取り消されると本読みする |
| 次に読む局面 (`next`) | 組み立てが止まった所で読みの無い局面の数。短い読みを待つ局面も含む |
| 止まった所 | 最初の展開・伸ばし直し・settle の何回目か (`round`・`settle_rounds_used`)。最後まで組めれば `finished` が真で、次に読む局面は 0 |

- 次に読む局面は、同じ読みの選び方で組む木が全体で読む量の下限です。読みの無い局面の先は、読むまで最善手が決まらず形が分かりません。
- 最後まで組める (`finished`) は登録できること (`ready`) を意味しません。登録できるかは、serve が出力を書くときに未展開の手で決めます。
- serve は、同じ局面に複数の条件の読みがあれば読む台の条件の読みを優先します。そのため、どの台に配られるかで木の形と次に読む局面が変わります。`--fingerprint` に台の本読みの指紋を渡すと、serve と同じく台の条件に行の `opts.multipv`・`opts.nodes` を重ねた条件を木の条件にし、短い読みもその条件のものだけを使います。`require_condition` の木はその条件の読みだけで数えます。繰り返すと、台帳を 1 回だけ読み込んで条件ごとに出します。指紋は台帳にある本読みの条件のものに限ります。
- `--fingerprint` を省くと条件を問わず、[台帳の読みの選び方](#台帳からの再生)と同じ順 (ノード数・PV 行数・指紋) で選び、短い読みも条件を問わずノード数 (`--skip-nodes`) が同じものを使います。`require_condition` は効きません。この数え方の木はどの台が組む木とも一致しないことがあり、次に読む局面はどの台の下限でもありません。
- `--skip-gap`・`--skip-nodes` と、行で `opts` を省いた項目の既定 (`--opp-n`・`--stop`・`--stop-run`・`--rounds`・`--extend`・`--extend-rounds`・`--settle-rounds`・`--draw`) は serve と同じ意味です。読む台の serve と同じ値を渡します。
- 台帳は 1 本だけ受けます。serve を `--imported-journal` 付きで動かした台の読みや複数の台の読みを含めるには、合流した台帳を渡します。
- 台帳は lock を取らず、開いた時点で改行まで確定した行だけを読み、ファイルを変更しません。追記中の台帳でも書き手を止めません。書き手が失敗して取り消した追記を読むことがあるので、結果は見積もりにだけ使います。台帳の全条件の読みをメモリに持つので、serve の起動と同じだけのメモリと時間がかかります。
- 既定は 1 木 1 行のタブ区切りの文で、`--json` で 1 木 1 行の JSON (`id`・`own`・`line`・`fingerprint`・`reused`・`next`・`finished`・`round`・`settle_rounds_used`) を出します。数え終えた木から順に出します。

#### `--snapshot-root`: 組めた所までの木と main を書く

```bash
book_mine tree estimate --journal /path/to/tree-journal.jsonl --from rows.jsonl --skip-gap 500 \
  --fingerprint <台の指紋> --snapshot-root /path/to/snapshots --memo-dir /path/to/estimate-memo
```

繰り返し実行するときは、写しの出力先だけを毎回変え、`--memo-dir` には同じ場所を指定します。写しを出さない見積もりにも使えます。台帳は毎回読み直し、木を組む途中で入力が一致した判定（本読みの省略の却下、再展開する手、補助読みで伸ばす手）だけを再利用します。指定を省くと保存も再利用もしません。

保存先は `<DIR>/<id>/<own>/<指紋または any>.memo` です。自分で管理する書き込み可能な場所を使ってください。破損や版違いを検出すると計算し直し、木ごとにその回に使った判定だけでファイルを置き換えます。入力から外れた木のファイルは残ります。不要になれば削除できます。

`--snapshot-root` は読み中の木を台帳から組み直して、途中の形を見るための出力です。写しの `<DIR>` はこの実行で作るので、無い dir を渡します (前の回や他の実行のファイルが混ざらないよう、回ごとに新しい dir を渡します)。同じ id・手番の行が重なり、同じ出力先に書くことになる入力は失敗します。木ごと・手番ごと・条件ごとに `<DIR>/<id>/<own>/<指紋>/` (指紋を省いたときは `any`) へ次を書きます。

| ファイル | 中身 |
|---|---|
| `d<深さ>.jsonl` | 組めた局面の直接の読み。読み終わった木の出力と同じ形で、`multipv[].cp` は[読みのログ形式](#読みのログ形式-export--add-reads-共通)と同じく手番の側から見た値 |
| `node_moves.tsv` | 組めた局面の手ごとの、組めた局面だけで伝播した値。読み終わった木の出力と同じ形で、値は局面の手番の側から見た値。読み終わった木と同じく勝ち宣言の局面は載らないので、main が宣言できる局面の盤上の手を通っても、その局面の行はありません |
| `snapshot.json` | `--json` の 1 行と同じ欄に、根ごとの main (`mains`) を足したもの |

`mains` の 1 件は、根から両方の手番で伝播後の 1 位の手を、木の局面が続く間辿った線です。

| 欄 | 意味 |
|---|---|
| `root`・`ply` | 根の局面と手数 |
| `value` | 根の伝播後の値 |
| `direct` | 根の直接の読みの 1 位の値 |
| `moves` | 手ごとの `ply` (指す前の局面の、根から辿った手数)・`move`・`value` (その手の伝播後の値。唯一手で先の局面をまだ読んでいなければ `null`)・`direct` (指した後の局面の直接の読みの 1 位の値。まだ読んでいない、または唯一手の局面は `null`) |
| `end` | main が止まった理由。`unread` は最後の手の先が読み待ち、`outside` は木で伸ばさない局面、`declaration` は入玉を宣言する局面 (根で宣言するときは `value` が宣言の値。伝播と同じく、宣言できる局面でも伸ばした盤上の手があれば盤上の手で辿る)、`no_moves` は手が無い局面、`cycle` は main の途中の局面に戻る手 |

- 登録の材料 (`own_nodes.tsv`・`STATUS`・`tree.db` など) は書きません。serve の出力先とは別の dir を渡します。
- 書くのは組めた所までの形で、読み中の serve の木と同じとは限りません。台帳に届いていない読みは入らず、逆に他の台が読んだ局面は先に入ることがあります。

#### 写しの登録可否と台帳の範囲

`--snapshot-root` と一緒に `--partial-registration` を渡すと、次の記録も書きます。省略すると書きません。

- `<DIR>/journal.json` は、開いた時点で最後の改行までに確定していた台帳の先頭 `bytes` バイトと、その範囲の `sha256` です。追記途中の末尾は含みません。`--journal-bytes N` を併用すると、先頭 N バイトだけを読み、同じ範囲のハッシュを書きます。N は 0 または改行直後の位置で指定します。
- `--exclude-offsets FILE` で、台帳から使わない行の先頭位置を 0 始まりのバイト数で、1 行に 1 件、昇順で指定できます。短い読みで本読みを省く判定の前に取り除きます。行頭以外、範囲外、重複はエラーです。`journal.json` の sha256 には取り除いた行も含むので、再現には位置の一覧も保存してください。
- 木ごとの `registration_status.json` には `partial: true`、`round`、`settle_rounds_used`、未決着の線の数 `unsettled`、次に読む局面数 `missing` とその局面 (手数を除いた局面のキー) の一覧 `missing_positions`、未展開手が上回る局面と手 `unresolved` を記録します。読みの条件が一つに決まるときだけ `fingerprint` も書きます。優先した条件は `snapshot.json` の `fingerprint` で確認できます。
- この写しの `ready` は、組み立てに失敗せず、`node_moves.tsv` に値のある手が 1 行以上あるときに true です。先が未読の手は直接の読みがあればその値を使い、値のない手は登録しません。未展開手や未決着の線があっても使えます。`settle_rounds` が 0 のときは `unsettled` は 0 です。未決着の線を数えられないときは `unsettled` が null、`ready` が false になります。

写しに完了の印 `STATUS` は書きません。

### 開発者向けの検証 (テスト): 台帳による並列読みの模擬

開発者向けに、エンジンを起動せず木の依存による worker の空きを調べるテストがあります。
バイナリには含まれず、serve の動作や入力ファイルを変更しません。

入力 TSV はヘッダーなしで、1 行に `state dir<TAB>journal path<TAB>tree id` を指定します。
`targets.jsonl` の受付済み範囲を `accepted.json` と照合し、`targets.status.json` の
今の世代で完了した木を読み込みます。手番が一意でない id は使えません。
台帳は state の指紋で選択し、現在の木の規則で最後まで再生できない木は理由とともに除外します。
台帳は lock を取らず、読込み開始時のサイズまでの確定行だけを使います。
追記中の未確定な末尾は無視し、元ファイルの切詰めや修復はしません。

```bash
BOOK_TREE_SIM_INPUT=/path/to/input.tsv cargo test -p tools --lib \
  book_tree::simulation::journal_simulation -- --ignored --nocapture
```

環境変数がなければ何もせず成功します。固定 seed 42 で 5・10・20・40 本を各 5 組と全件を
128 worker に積みます。5・10 本は先読みなし、20・40 本と全件は先読みなしと
先読み上限 128・64・32 × 代用時間の平均・最大を標準出力に出します。
抽出は 20・40・5・10 本の順で行います。
本数が足りない部分集合は省きます。受付順は入力の state dir の初出順、同じ state 内では
元の受付順 (`target.order`) の順です。priority は各 serve の値をそのまま使います。
同じキーは 1 回だけ読み、各木には自身の台帳の答えを渡します。

本来の要求は preflight で使ったキーを対象に、そのキーを求めた木の秒数の最大を使います。
先読みは本来の要求を配った後の空きだけを使い、同じキーの読みが実行中なら待ちます。
先読みでも本来の要求になるキーには同じ秒数を使います。それ以外は、その組の全標本の台帳に
ある答えの最大です（そのキーを本来要求しない木も含みます）。どの台帳にも無いキーは、
本来の要求のキー別秒数の平均 (`mean`) または最大 (`max`) で代用し、その先を展開しません。
台帳に無い読みを打ち切ることは有用な合流も失い得るため、偏りの向きは決まりません。

予測は、依存の推移閉包が読み済みで循環を含まない局面から行います。
`level` に無い MultiPV の手は読みの値のまま比較します。浅い再発見、伸ばし直し、
回の途中で別の枝から `level` に入る合流によって、予測が外れることがあります。
影は元の定義から作り、本体の force と予測を合わせ、rounds・extend_rounds・settle_rounds を 0 にして台帳で進めます。
本体が読みを取り込んだときと影の不足に読みが来たときに作り直します。
構築・依存解析・展開の処理単位を数え、1 回 500,000 単位で打ち切った影は捨てます。
1 周回の作り直しは、単位の合計が `--prefetch-work` に収まる分 (通常 1 本、最大 4 本) とし、残りは更新が必要な印を保持して次の周回の最初から処理します。
後回しの周回では模擬の時計を進めないので、この本数の上限は T′ に影響しません。

表の時間は秒です。`T_sec` は先読みなしの完了時刻、`Tprime_sec` は先読みありの
全木の完了時刻、`delta_sec` と `delta_pct` は T′ − T とその割合 (%) です。
`workers_done` は外れた先読みを含む全 worker の終了時刻です。
先読みなしの行には `L_sec`（本来の読み時間の総和 / worker 数）、`1-L/T`、
`utilization_20`（全時間を 20 等分した区間ごとの worker 使用率、0〜1、コンマ区切り）も出します。
先読みなしはキー別最大時間と全キー平均時間の両方を出し、`baseline_timing` で区別します。
平均時間の場合の L は ceil(キー数 / worker 数) × 平均時間です。
先読みありの比較対象はキー別最大時間です。`N` / `U` / `mixed` は木の数 / 本来の要求の
共有キー数 / 複数の読み条件を含むキー数です。
`read` / `used` / `wasted` は先読みしたキー数 / 最終的に木が使った数 / 外れた数、
`absent` / `absent_pct` はどの台帳にも無い先読みの数 / 先読みに対する割合です。
`waste_worker_sec` は外れに費やした worker 秒の合計です。
`same_wait` は同じキーの先読みを待った秒数の合計、`other_wait` は別の先読みを外すと
空く枠に入れた本来の要求の待ち秒数の合計です。共有キューのキーを 1 要求として数えます。
`same_p95` / `other_p95` はそれぞれ 1 要求あたりの 95% 点で、待ち 0 の要求も含みます。
`same_positive` / `other_positive` はそれぞれ待ちが正の要求キー数、
`same_max` / `other_max` はその最大秒数です。
`max_concurrent` はまだ本来の要求になっていない先読みの同時実行数の最大です。
`added_round_X` は本体の `round_reports` の added の総和です。既存の added は手数ではなく、
木・回ごとの伸ばし直した局面 X を数えます。`added_moves` は最終的な force の手数の総和で、
木ごとに同じ X・手は 1 回だけ数えます（初期 force は空）。
`read` は共有されたキー数なので、この追加手数と同じ単位ではありません。
`unread_X_round` / `cyclic_X_round` は依存に未読 / 循環（祖先を含む）があり予測を除外した
局面 X の数です。対象は手を比較する自分の手番・深さ内・展開手ありの局面で、
同じ木・回・X は作り直しをまたいで 1 回だけ数えます。両理由のある X は両方に数えます。
`work_limits` は処理上限で影を丸ごと捨てた試行数です。正常な候補 0 件とは区別し、
未完の依存解析の内訳は集計しません。
`no_slot_keys` は候補として得られた後、先読みを配る前に本来の要求になったキー数です。
本来の要求と先読み上限により空きが無い場合を含み、共有キーを 1 回だけ数えます。
候補が取り消された後も追跡するため、予測時点で配れなかったキーの参考値です。
これらは追加手数の排他的な内訳ではなく、予測を妨げた理由別の観測数です。
`rebuilds` / `rebuild_max_sec` / `rebuild_total_sec` は影を作り直した回数と実測時間の最大 / 合計です。
模擬の時計には影の計算時間を加算しません。

この模擬は全木を時刻 0 に積み、失敗・再試行・起動時間を含みません。
台帳に無い先読みが 5% を超える場合は代用時間への依存も合わせて判断してください。
標本で効果が小さくても、波で積む運用や積み続ける運用の効果を否定する結果にはなりません。

### 別の台帳の読みの取り込み

**`tree import-journal` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--from-journal PATH` | 必須 | 取り込み元の台帳。書き込み中の台帳は拒否する (複製してから渡す)（繰り返し可） |
| `--offsets PATH` | — | ソースごとの再開位置を保存する JSON |
| `--exclude-readings PATH` | — | 取り込まない読みの JSONL |
| `--fingerprint VALUE` | — | 取り込み元の条件の指紋。省略時は全条件 |
| `--accept-fingerprint FP` | — | 互換用の旧フラグ。動作には影響しないが、FP は 64 桁の小文字の 16 進数に限る（繰り返し可） |
| `--journal PATH` | 必須 | 取り込み先の台帳 |
| `--engine PATH` | 必須 | USI エンジンの実行ファイル |
| `--engine-option Name=Value` | — | `EvalFile` または `EvalDir` が必須。繰り返し可。[共通の指定規則](#エンジンオプションの指定規則)を参照 |
| `--nodes N` | 必須 | 1 局面の探索ノード数（1 以上） |
| `--multipv N` | `3` | 読む候補手の数（1 以上） |
| `--hash N` | `1024` | エンジン 1 プロセスの USI_Hash（MB、1 以上） |
| `--threads N` | `1` | エンジン 1 プロセスあたりの探索スレッド数（1 以上） |
| `--force` | off | 互換性のために受理する旧フラグ (効果なし) |
| `--on-conflict VALUE` | `reject` | 取り込み先と値の違う重複の扱い。keep-existing は取り込み先の値を残す (取り込み元内の食い違いは飛ばす)（reject・keep-existing） |
| `--conflicts-out PATH` | — | keep-existing で残さなかった読みの一覧 (TSV) の書き出し先。keep-existing でだけ使い、必須 |

別のマシンの台帳 (複製したもの) の読みを、それぞれ元の条件を保持して足します。指定した `--threads` (既定 1) は表示用の指紋の計算に使います。取り込みの可否は各行に記録された読み条件で検査します。

```bash
book_mine tree import-journal --from-journal /path/to/other-machine-journal.jsonl \
  --journal /path/to/tree-journal.jsonl \
  --engine /path/to/engine \
  --engine-option "EvalFile=$SHOGI_DATA/nnue/model.bin" \
  --engine-option DrawValueBlack=-70 --engine-option DrawValueWhite=70 \
  --nodes 1000000000 --multipv 3 --hash 1024
```

`--from-journal` は複数回指定できます。指定順に 1 本ずつ処理し、取り込み先の読み込みと排他 lock の取得は実行全体で 1 回です。同値の重複、食い違い、先読みの印は、同じ順序で 1 本ずつ実行した場合と同じように扱います。`reject` では後のソースに食い違いがあっても実行全体を拒否し、何も追記しません。`keep-existing` の一覧は全ソース共通の 1 ファイルになり、`incoming_provenance` でソースを識別できます。同じ実体の取り込み元・取り込み先、正規化後に重複するソース、台帳と同じ一覧出力先は拒否します。

繰り返し取り込むときは `--offsets /path/to/import-offsets.json` を指定できます。ファイルが無ければ全ソースを先頭から処理して作成します。ソースごとに最後の完全行の末尾バイト位置と署名を保存し、次回はその位置から後の完全行だけを解析します。差分の読み込み中に同じ条件・局面・値の行を集約し、保持する読みは異なる値の数に比例します。同値行の先読みの印は集約先に引き継ぎます。新しい完全行が無ければ解析しません。改行のない末尾は次回に回し、保存位置を進めません。空ファイルや完全行のない全体読み込みはエラーですが、検証済みの保存位置からの新しい範囲が空なのは正常です。

署名は保存位置までの先頭最大 4096 バイト、区切りの `|`、保存位置直前の最大 4096 バイトを連結した SHA-256 です。保存位置が現在の完全行の末尾より後、または署名が不一致なら、ソースを先頭から取り込み直して `rewritten=1` を表示します。同値の行は飛ばします。この署名は両端の検査であり、検査範囲外の変更は検出できないため、ソースは追記専用として扱ってください。

再開状態は取り込み先の正規化パスと実行終了時の長さ・同じ方式の署名、除外リストのファイル全体の SHA-256 と `--fingerprint` のフィルタ値 (各々指定なしなら null) も保持します。取り込み先のパス、保存済みの長さの先頭・末尾それぞれ最大 4096 バイトの署名、除外リストの SHA-256、指紋フィルタが一致しなければ失敗します。取り込み先が保存済みの長さより短い場合も失敗します。取り込み先の作り直しや除外リスト・指紋フィルタの変更時には、**新しい取り込み先を用意し、offsets ファイルを削除して**先頭から実行してください。`fingerprint` は指定なしの null も含めて必須です。ソースごとの `destination_conflicts` も必須で、競合がなければ空のリストにします。未知の項目を含む状態ファイルも拒否します。状態の読み込み・検証は取り込み先の排他 lock の下で行います。状態用の一時ファイルは追記前に同じ dir に作成し、台帳の追記に成功した後で同期・原子的な置換・dir の同期を行います。置換前の失敗時は古い状態を保ちます。その実行で指定しなかったソースの状態も保持します。offsets の親 dir は先に作っておきます。台帳・除外リスト・一覧と offsets を同じ出力先にはできません。

`--exclude-readings /path/to/excluded.jsonl` は、取り込まない読みを次の JSONL 形式で指定します。

```jsonl
{"key":"4k4/9/9/9/9/9/9/9/K8 b -","ply":1,"nodes":1000000000,"sec":12.5}
```

`key`・`ply`・実測の `nodes`・`sec` がすべて一致する行を、重複の集約・取り込み先との照合より前に除き、`excluded` に数えます。`sec` は JSON から読み取った f64 の値で完全一致させるため、台帳の値をコピーしてください。`-0.0` と `0.0` は同じ値として扱います。空行は無視し、不正な行はエラーにします。除外照合には識別子の 16 バイトのダイジェストを整列した配列を使い、メモリは約 16 バイト × 件数です。対象は取り込み先が既にメモリに保持する台帳索引の読みの部分集合なので、既存の索引と同じ規模に収まります。

各ソースの結果を `source=<path> start=<byte> end=<byte> appended=<件数> skipped=<件数> conflicts=<件数> excluded=<件数>` と表示し、保存位置を破棄したソースには `rewritten=1` を加えます。その後に `fingerprint=` と全ソースの `source_fingerprint=`、最後に合計の `appended=<total> skipped=<total> conflicts=<total>` を出します。範囲取り込みの出どころには、その範囲で読んだ完全行の SHA-256 を使い、開始位置が 0 より大きければ `:offset=<start>` を付けます。開始位置 0 の出どころの書式は開始位置を指定しないときと同じです。

`--fingerprint <FP>` を指定すればその条件だけ、省略すればすべての条件を取り込みます。取り込み元は共有 lock で読み、ファイルを変更しません。serve などが書き込み中の台帳は拒否するので、複製してから渡します。改行で終わらない末尾の行は無視します。各行の条件から指紋を計算し直して元の指紋と一致することと、その条件で読みが妥当なことを検査します。

取り込み先の台帳は排他 lock を取って追記するので、その台帳を使っている serve を止めてから実行します (使用中なら lock の取得に失敗して何も書きません)。動かしたまま取り込む場合は、[serve の受付 dir](#動かしたまま別の台帳を取り込む) に台帳の複製を置きます。

同じ指紋・同じ局面の読みが取り込み先と取り込み元の両方にあるとき、値 (MultiPV の手・評価値・深さと bestmove) が同じなら取り込み元の行を飛ばします。取り込み先と値が違う重複の扱いは `--on-conflict` で選びます。取り込み元の不正な行と、取り込み元内の同じ条件・同じ局面で値が食い違う後続行は、serve の読み込みと同じ規則で飛ばします。指紋別の `invalid`・`conflicting` 件数を標準エラーに出します。borrow value/cut と tree register の台帳照合も同じ規則を使います。`engine_version` の違いでは拒否しません。範囲読み込み時の代表版はその範囲で最初に分かった版で、全体読み込みの代表版とは異なる場合があります。版は参考情報であり、指紋や読みの採否には影響しません。

範囲をまたぐソース内の食い違いも `conflicting` として飛ばします。新しい範囲の行が宛先と食い違う、または範囲内に同じ条件・局面で複数の値がある場合だけ、対象の条件・局面を集め、同じソースの先頭から保存位置までを一度だけ行単位で読み直します。検査・フィルタ・除外を通った最初の同条件・同局面の値と異なる行は、ソース内の食い違いとして飛ばします。`reject` でも成功して保存位置が進み、宛先の `conflicts` 件数や TSV 一覧には含めません。初出の値と同じ行、または先行範囲に該当行がない行は通常の宛先競合として扱います。対象がなければ先行範囲の追加読み込みはありません。照合用のメモリは対象の条件・局面の数と一行の大きさに依存し、先行範囲の行数には比例しません。offsets のソースごとの項目には、保存位置と署名に加え、`keep-existing` でソースの最初の値を取り込み先との競合により残せなかった条件・局面の識別子を `destination_conflicts` に保存します。識別子は 16 バイトのダイジェストの hex 表記で、値の履歴は保存しません。差分行が取り込み先と同値でも、この識別子に該当すれば先行範囲を照合し、ソース内で食い違う行とその先読みの印を除きます。保持件数は競合した識別子の数に比例します。ソースを先頭から取り込み直すときはリストを空にし、その実行の競合から作り直します。

| `--on-conflict` | 値の違う重複があるとき |
|---|---|
| `reject` (既定) | 1 件でもあれば取り込み全体を拒否し、台帳を変えない |
| `keep-existing` | 取り込み先の値を残し、残さなかった読みを `--conflicts-out` の TSV に書く。`--conflicts-out` は必須で、`reject` では指定できない |

複数のマシンが同じ条件で読んだ台帳を合わせるときなど、食い違いを一覧で確かめて扱いを後から決めたいときに `keep-existing` を使います。一覧の列は `key`・`ply`・`existing_bestmove`・`existing_cp`・`incoming_bestmove`・`incoming_cp`・`incoming_provenance` で、評価値は MultiPV の 1 本目です (bestmove が `win` の読みは空)。一覧の出力先の dir は先に作っておきます (台帳の dir と違い、作りません)。同じ名前のファイルがあれば置き換えます。タブ・LF・CR・`\` は `\t`・`\n`・`\r`・`\\` と書きます。食い違いが 0 件でもヘッダだけの一覧を書きます。一覧は読みを追記する前に書くので、一覧を書けなければ読みを追記せずに失敗します (台帳の末尾の書きかけの行は、台帳を開くときに切り詰めます)。一覧の出力先が取り込み元・取り込み先の台帳と同じなら拒否します。件数は、取り込み元の同じ指紋・同じ局面の行を 1 つにまとめた後の数です。標準出力の最後の行は `appended=<追記> skipped=<飛ばした (食い違いを含む)> conflicts=<食い違い>` です。食い違いのあった局面を使う木の出力は、残した値で伝播したものとは限らないので、登録の前に `tree replay` で作り直すかを確かめてください。

`--accept-fingerprint <FP>` と `--force` は互換性のため受け付けますが、動作を変えない非推奨の指定です。ただし、`FP` の形式は検査されます。エンジンの版や参照ファイルの内容を取り込み先と照合する必要はありません。

標準出力の `source_fingerprint=` は、取り込む条件の指紋をカンマ区切りで列挙します。

`--engine`・`--engine-option`・`--nodes`・`--multipv`・`--hash` は CLI の互換性のため引き続き受け付けます。これらから計算した指紋を `fingerprint=<FP>` と表示しますが、取り込む行の条件は書き換えません。各行の出どころには元の行の SHA-256・指紋・パスなどを残します。全件を検査してから追記し、標準出力に追記数・飛ばした数を出します。

### 出力と登録可否

木ごとの出力先に `registration_status.json` と使用した読みの `d<段>.jsonl` を書きます。ready の場合は `own_nodes.tsv`、両方の手番の局面の手ごとの伝播後の値 `node_moves.tsv`、`tree.db`、`tree_rule.db`、参考値の `tree_bp_min.db`、根の表と最後の集計を含む `report.txt` を出します。min はライブラリの `backprop_file_with` を呼びます。参考値の生成・読み込みに失敗した場合は報告し、min 欄を空値として他の成果物を完成させます。report.txt は根の候補、伸ばし直し、警告と最後の集計を含みます。

`depth` 未満で未展開手が上回る局面が残ると `ready:false` と `unresolved` を記録し、`NOT_READY` にします。これは計算自体の失敗ではありません。rounds を増やす場合は、同じ `id` で `opts.rounds` を増やした行を足すと新しい世代で読み直します。読みは同じ台帳から再利用できます。途中・失敗・ready:false の出力先には `own_nodes.tsv`・`node_moves.tsv` を残しません。ready のときも全出力が完成してから登録材料を公開し、その後に DONE を書きます。

`registration_status.json` は `ready`・`unresolved` と、木の `depth`・`extend`・`stop`・`stop_run`・先後の循環値を記録します。木の全ての読みが同じ条件と確認できる場合だけ `fingerprint` (台帳の settings.fingerprint と同じ 64 桁) を持ちます。serve と replay の両方が出力し、異なる条件や由来の不明な読みが混ざる場合は鍵を省きます。

`node_moves.tsv` は木が届く局面すべて (こちらの手番も相手の手番も) の手を、伝播後の値の順に 1 行ずつ並べます。列は `key`・`ply`・`level` (根からの段)・`remaining` (通常区間の残り段数 = max(depth − level, 0)。延長区間では 0)・`nodes` (読みのノード数の上限)・`move`・`value` (手番の側から見た伝播後の値。伸ばしていない手も木の別の局面に合流すればその子の値を使い、合流しなければ 直接の読み)・`expanded` (木の辺として伸ばした手なら 1。合流だけで子の値を使う手は 0 のまま)・`rank` です。勝ち宣言など、指し手を持たない読みの局面は載せません。

### `tree lines`: 延長線と実戦手の打ち切り理由

**`tree lines` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--dir PATH` | 必須 | 完了した木の出力先 |
| `--out TSV` | — | 延長線の一覧。省略した一覧は標準出力。指定先の親ディレクトリは先に作成し、木のディレクトリ外にある未使用のファイル名を指定 |
| `--game-out TSV` | — | 実戦手の一覧。省略した一覧は標準出力。指定先の親ディレクトリは先に作成し、木のディレクトリ外にある未使用のファイル名を指定 |
| `--depth N` | — | 通常深さ。保存値が無い出力では `node_moves.tsv` の `level` と `remaining` から復元し、復元できない場合は指定が必要 |
| `--extend N` | — | 延長段数。保存値が無い出力では指定が必要。延長なしは 0 |
| `--stop CP` | — | 打ち切り値。保存値が無い出力では既定 300。別の値で読んだ木には実際の値を指定（0〜30000） |
| `--stop-run N` | — | 止める連続数。保存値が無い出力では既定 1（1〜10） |
| `--paths PATH` | — | 実戦手順を含む paths.tsv。既定は出力先の `paths.record.tsv`。古い出力や replay でこの記録が無ければ元の paths.tsv を指定 |

`STATUS` が DONE の世代ディレクトリから、延長の先と実戦の各手の値がどこまで読めているかを調べます。エンジンや台帳、キューの state は不要です。

```bash
book_mine tree lines --dir /path/to/trees/id/b/g1 \
  --out extension.tsv --game-out game.tsv
```

延長線は `depth` 段の局面ごとに 1 行です。`extend = 0` では見出しだけを出します。読みの MultiPV 1 位を順に辿り、根を除いて STOP (`stop_run` を含む木の規則) を適用します。`start_propagated_black` は開始局面の伝播後の値です。辿った手が一つでも、その手順上での伝播後の最善手と異なれば `deviates` は 1、すべて一致すれば 0 です。`stop` の行は読みの 1 位を辿った先で `|v| >= stop` に達したことを示します。その終点の読みで伝播値まで確定できるのは、`deviates=0` で、終点の値が実際に伝播に使われた場合です。

実戦手は、着手前の局面が木にある手を実戦手順の順に 1 行ずつ出します。手順番号と手順内の手数は 1 始まりです。`propagated_value_black` と着手後に辿る最善手は、その手までの実戦手順を祖先に含め、木と同じ negamax で求めます。実戦手の `plies` と `moves` には着手後の手だけを含めます。実戦手が MultiPV や展開済みの辺に含まれない区間を挟んでも、祖先へ戻る手順には千日手の値を使います。

| `reason` | 停止した理由 |
|---|---|
| `stop` | 根を除き、読みの 1 位の絶対値が STOP 以上に達し、木の規則で止めた (`stop_run` が 2 以上なら連続数に届いた局面だけ)。実戦手を着手前の局面から伸ばせなかった場合は、実戦手自身の読みの絶対値が STOP 以上ならその値、局面の読みの 1 位が -STOP 以下 (どの手も負け) なら実戦手の値 (無ければ 1 位の値) で止まったとする。1 位だけが STOP 以上で実戦手の値が STOP 未満なら決着とせず `unexpanded` にする。`stop_run` が 2 以上で MultiPV 外の実戦手が既知の局面に合流するときは、着手先の 1 位の値を使い、実戦手と木のすべての親で連続数に届くときだけ `stop` にする。1 位の値がない局面では連続が切れる。着手先が未読なら実戦手の値または代替値で連続を判定する |
| `cap` | `depth + extend` 段の上限に到達。実戦手の着手前の局面がこの段にあり、着手先の読みが無い場合も含む (終点はその局面) |
| `mate` | 王手を受けて合法手が無い、または終点の読みの値が詰みの符号化範囲内 (USI の mate は符号付き `30000 - 手数` として保存) |
| `no-legal` / `declaration` | 王手を受けておらず合法手が無い / 読みの `bestmove` が `win` |
| `repetition` | 手順上の局面に戻った。実戦の着手そのもので戻った場合も含む |
| `unexpanded` | 先の局面を読んでいない手で値が止まる。伸ばし直し後に残った未解決手も含む |
| `missing-read` | 木にあるはずの読み、または辿る手の読みが無い |
| `merged` | 延長線が別の短い経路から展開済みの局面に合流。合流先の `end_level`・`end_key` と、その手順で伝播した値を出す |

延長線は合流先で止まります。合流先が `depth` 段なら、その局面を起点とする行で以降を確認できます。実戦手の最善手順は合流先の手も辿り、合流回数を `merges` に出します。標準出力には理由ごとの延長線数と実戦手数を出します。実戦手の `merged` 集計には、合流を通った行を停止理由とは別に数えます。延長段数の保存値が無く、どの読みも指定した上限に届いていなければ、`--extend` が大きすぎる可能性を標準エラーに出します。

`unexpanded` の `end_value_black` は、先を展開していない手の単独の読みの値です。その手の読み自体が無ければ空欄です。指し手の値が無い終局では伝播と同じく 0、反復では手番別に保存された循環値を使います。循環値の保存がない古い木では、再計算は保存のない側を 0 とし、その側の手で反復した終点の値は空欄です。詰みの符号化範囲にある `score cp 29900` のような値は、保存された数値から USI の mate と区別できません。

### 定跡の元データへの登録

**`tree register` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データの表 (TSV) |
| `--schema PATH` | — | 語彙と読み条件の表を置いたディレクトリ |
| `--journal PATH` | — | 指紋の無い木の読みを照合する台帳 (読み取り専用)。候補を全て繰り返し指定（繰り返し可） |
| `--since VALUE` | 必須 | 足す行の since 列。空文字列・空白だけの値・タブ・改行は不可 |
| `--note VALUE` | 空文字列 | 足す行の note 列の末尾に付ける文（タブ・改行不可） |
| `--alt-gap CP` | `40` | main からこの値未満の差の手を alt にする（0 以上） |
| `--bench-expanded` | off | 木の中で先の局面を読んだ手 (value_kind が tree:K) は、main との差が --alt-gap 以上でも bench (控え) の行で残す |
| `--bench-single` | off | 直接の読みの手 (value_kind が single) と、木の中で先を確かめられない手 (unknown) は、main との差が--alt-gap 以上でも bench (控え) の行で残す |
| `--replace-curated` | off | curated の行がある局面でも、main の source が置き換えてよいものなら main を木の 1 位に替える |
| `--skip-keys FILE` | — | 取り込まない局面の SFEN キーを 1 行に 1 つ書いたファイル |
| `--node-sources PATH` | — | 取り込む局面と採用した木の番号 (引数順、0 始まり) を書く TSV |
| `--conflicts PATH` | 必須 | main を残して木の 1 位と食い違った局面の一覧 (TSV)。まだ無いファイルに限る |
| `--apply` | off | 元データを書き換える。省くと集計と食い違いの一覧だけを出す |
| `--switch-rule line\|propagated` | `line` | main を木の 1 位に替えるかの決め方。line は --keep-line・--keep-min-depth で元の main を残し、propagated は登録後の元データを master audit と同じ伝播で解き、木の 1 位の値が手の先の局面から来て元の main を上回る局面を替え、木の 1 位の値が 1 段なら替えない (--single-enqueue-out でその手を伸ばす木を出す) |
| `--single-enqueue-out PATH` | — | --switch-rule propagated で、1 位の値が 1 段なので替えなかった局面ごとに、その局面を根にしてその手を `game` に入れた tree enqueue --from の行 (JSON Lines) の出力先 |
| `--single-depth N` | `6` | キューの行の段数（1〜20、--single-enqueue-out が必要） |
| `--single-priority N` | `100` | キューの行の priority の基準。並べた順位 (0 始まり、99 で頭打ち) を足す（0〜999901、--single-enqueue-out が必要） |
| `--single-max N` | — | キューの行の数の上限 (並べた順で先から)（--single-enqueue-out が必要） |
| `--single-opp-n N` | `3` | キューの行の相手の手の数 (1〜8)（--single-enqueue-out が必要） |
| `--single-stop CP` | `300` | キューの行の打ち切り値 (1〜30000)（--single-enqueue-out が必要） |
| `--single-rounds N` | `3` | キューの行の読み直し回数 (0〜10)（--single-enqueue-out が必要） |
| `--single-draw-black CP` | `-70` | 先手番で循環に入る手の値 (-30000〜30000)（--single-enqueue-out が必要） |
| `--single-draw-white CP` | `70` | 後手番で循環に入る手の値 (-30000〜30000)（--single-enqueue-out が必要） |
| `--single-tag VALUE` | `single` | キューの行の id `<tag>_<根の手数>_<局面の hash>_<b\|w>` に入れる名前 ([A-Za-z0-9_-] の 1〜40 文字)（--single-enqueue-out が必要） |
| `--exclude-queue PATH` | — | 既に積んだ木のキュー (JSON Lines)。繰り返して複数。直接の読みの手を、その局面の手番の側で`game` の depth 手以内に指す木か、その手を指した後の局面を根に同じ側で読む木があれば、その手を行に入れない（--single-enqueue-out が必要、繰り返し可） |
| `--walk-table PATH` | — | `master walk --table` の表。繰り返して複数 (重みは足す)。局面の重みを、side が局面の手番の側と同じ行のうち手順がその局面を通るか、その局面で止まる行の重みの和 (1 行で同じ局面は 1 回) にして、重みの大きい順に並べる（--single-enqueue-out が必要、繰り返し可） |
| `--single-min-weight X` | `0.0` | `--walk-table` の重みがこの下限未満の局面は行にしない（有限の非負数、`--walk-table` が必要） |
| `--single-priority-band W=P` | — | 重みの下限 W（有限の非負数）と優先度 P（0〜1000000）。重み以下の W のうち最大のものを使い、該当しなければ `--single-priority` と順位で決める（`--walk-table` が必要、繰り返し可、W の重複不可） |
| `--keep-line CP` | `20` | `--switch-rule line` のとき、登録後の伝播で元の main が木の 1 位をこの差以上上回れば main を残し、食い違いの一覧に出す（0 以上、0 で比較しない） |
| `--keep-min-depth N` | `1` | `--switch-rule line` のとき、元の main の値がこの段数以上先の読みから来た場合だけ main を残す。0 なら直接の読みも対象 |
| `--bridge-replies` | off | 比べる伝播で master audit --bridge-replies と同じく相手の手番の局面を補う |
| `--opp-bench` | off | 比べる伝播で master audit --opp-bench と同じく、相手の手番の局面で読みの値のある bench (控え) も使う（--with-bench と併用不可） |
| `--with-bench` | off | 比べる伝播で master audit --with-bench と同じく、bench を両方の手番で使い 1 つのグラフで解く |
| `--draw-value-black CP` | `-70` | 比べる伝播で先手を自分として解くときの千日手の値 (master audit と揃える) |
| `--draw-value-white CP` | `70` | 比べる伝播で後手を自分として解くときの千日手の値 (master audit と揃える) |
| `--auto-skip-flip OUT` | — | 登録した元データを master cycles と同じ伝播で解き、反転キーで合流した局面で止まる (その向きの値を保てない、保証検査でその向きに破れる) なら、まず木ごとに独立に除く局面を探す。その後は全部の木の局面から絞り、通るまで足す。足した局面の SFEN キーをこのファイルに書く (--skip-keys の形)。省くと検査しない |
| `--auto-skip-flip-jobs N` | `4` | --auto-skip-flip で並列に回す試行の数。1 なら逐次（1 以上、--auto-skip-flip が必要） |
| `--auto-skip-flip-rounds N` | `10` | --auto-skip-flip で木ごとの探索の後に取り込まない局面を足し直す回数の上限（--auto-skip-flip が必要） |
| `TREES...` | 必須 | ready の木の出力先。同じ局面は、通常区間の残り段数 (remaining) の大きい木を使う（繰り返し可） |

```bash
book_mine tree register --master moves.tsv --since 20261022-tag --note "計画の名前" \
  --conflicts conflicts.tsv [--schema schema] [--journal journal-copy.jsonl] [--alt-gap 40] [--bench-expanded] [--bench-single] [--replace-curated] [--skip-keys skip.txt] \
  [--switch-rule line [--keep-line 20] [--keep-min-depth 1] | --switch-rule propagated [--single-enqueue-out single.jsonl [--exclude-queue queue.jsonl]... [--walk-table walk.tsv [--single-min-weight 0.001] [--single-priority-band 0.05=1]...]]] \
  [--bridge-replies] [--opp-bench | --with-bench] [--draw-value-black -70] [--draw-value-white 70] [--auto-skip-flip found.txt [--auto-skip-flip-jobs 4] [--auto-skip-flip-rounds 10]] [--apply] <木の出力先>...
```

ready の木 (`STATUS` が DONE) の `node_moves.tsv` を読み、定跡の元データの表 (TSV) に手を登録します。`--apply` を省くと元データは書き換えず、集計と食い違いの一覧だけを出します。`--conflicts` はまだ無いファイルにしてください (既にあれば何もせずに止まります。確認だけの実行でも書くので、元データや木の出力を上書きしないためです)。確認だけの実行と `--apply` の実行では、一覧を別のファイル名にします。`node_moves.tsv` の無い古い出力先は `tree replay` で作り直してから渡します。

`--node-sources <FILE>` で登録する局面と採用した木の番号を TSV (`key`・`tree`、木は引数順に 0 始まり) に書けます。既存のファイルは上書きしません。取り込まない局面とその反転を除いてから、木の間の重複を解いた結果です。

`--skip-keys <FILE>` で、一部の局面だけを登録から除外できます。ファイルは 1 行に 1 局面の SFEN キー (盤・手番・持ち駒の 3 フィールド) を書きます。手数つきの 4 フィールドも受け付けます。SFEN を局面として読み直して正規化するため、手数 (`+1` などの表記を含む) や持ち駒の並び順の違いは照合に影響しません。空行と、前後の空白を除いて `#` で始まる行は無視し、不正な SFEN はファイル名・行番号つきでエラーにします。指定した局面と、その先後反転キーで合流する局面を除外します。指定局面には main・alt を足さず、既存の全行の main・評価値・控えなども変更しません。指定局面の子の局面 (木の先) の行は今までどおり足されます。

複数の木にある同じ局面は 1 局面として数え、「指定で取り込まなかった局面 N」を出します。「木どうしで 1 位が違った局面」は除外した局面を含みません。ファイル内の重複は正規化後にまとめ、指定した向きも反転した向きも木に無かった指定は「指定したが木に無かった局面 M」に数えます。木の行ではない既存の元データの局面は、反転キーも木に無い場合、`--skip-keys` に書いても問題は解消せず、この M に含まれます。その場合、原因は木が足した先の局面の手にあるため、別に調べる必要があります。

対局で定跡を直接のキーだけで引く (先後反転した局面の項目を引かない) なら、反転キーで合流する局面を登録から除く必要はありません。`--skip-keys`・`--auto-skip-flip` を付けずに登録し、続く `master cycles`・`master rejoin` (外部定跡の値を入れる `borrow value` も) に `--direct-lookup` を付けます (`master cycles` の「反転キーで合流した局面で止めない」)。`--bridge-replies` を付けた登録と `master audit` の伝播は反転した局面へ辺を張らないので、反転キーでは止まりません。`--bridge-replies` を付けない `--switch-rule` の伝播と `master audit` には `--direct-lookup` に当たる指定が無く、今までどおり止まります。

`--auto-skip-flip <OUT>` を付けると、登録した元データを `master cycles` と同じ伝播 (千日手の値は `--draw-value-black`・`--draw-value-white`、相手の手番の局面は補わない) で解き、反転キーで合流した局面で止まるか (その向きの値を 1 行で保てない、または保証検査で反転キーで合流した向きに破れる局面がある) を確かめます。止まるなら、木を取り込まない元データだけでは反転キーで止まらないことを確かめ、取り込まない局面を探します。

探す途中の組は「軽い検査」で調べます。軽い検査は、main を替えるかを決める登録の中の伝播 (`--switch-rule`) を省いて登録した元データを同じ伝播で解きます。省いた判定は main と alt を入れ替えるだけで、局面の手とその値は変えないので、結果が元の検査と違うのは、同値の手の選び方が手の並びに左右される場合だけです。全部の木の検査、止まる木の確認、見つけた局面を除けば通ることの確認は、元の検査 (`--switch-rule` の伝播を含む登録) でします。

最初に一度だけ、木ごとに独立に調べます。

- 元データと木 1 本だけ (既存の `--skip-keys` を適用) を軽い検査で調べ、止まる木を元の検査で確かめて集めます。
- 止まる木ごとに、その木の未除外の全局面を候補にして、取り込まなければその木だけで通る小さい組を、候補を半分ずつ軽い検査で確かめて探します (局面を除いて通った後に、さらに除いても止まり直さない場合、試行は見つかる局面の数 × 候補数の対数ほど)。全部除いても反転キーで止まる木や、見つけた組を除いても元の検査で通らない木の結果は捨てます。
- 見つけた局面を木の入力順・木の中は発見順でまとめ、同じキーの重複を除いて取り込まない局面に足します。木ごとの探索は同じ初期の skip を使い、他の木の結果には依存しません。

その後は全部の木を検査し、止まるなら次を通るまで繰り返します。木どうしの組み合わせで初めて止まる場合もここで調べます。

1. 全部の木の未除外の全局面 (キーの昇順) を候補にして、取り込まなければ全部の木で通る小さい組を探します。候補を 6 個に分け、その部分だけを除いた組を並列に軽い検査で確かめ、通った最初の部分をさらに分けます。どの部分だけでも通らなければ、後ろの部分から順に、要る局面を拾います。
2. 見つけた組を除いた全部の木を元の検査で確かめ、通れば取り込まない局面に足して終わります。
3. 全部除いても軽い検査で止まるとき、または見つけた組で通らないときは、木の一覧からそれだけで止まる組 (原因の木。どの 1 本を除いても止まらなくなる組) を delta debugging (ddmin) で絞り、原因の木が取り込む局面から、取り込まなければ原因の木だけで通る組 (どの 1 つを戻しても止まる組) を同じく絞って足します。この探索は全部元の検査でします。その後、全部の木でもう一度確かめます。

局面を除いた途中の組や木を減らした途中の組が反転キー以外の理由で止まったときは、その組を「通らない」「反転キーでは止まらない」組とみて探し続けます (標準エラーに最初の 1 件と件数を出します)。木を 1 本も取り込まない元データだけで止まるときは、木からは直せないのでエラーで止まります。

元データと木は 1 回だけ読み、試行ごとの登録と伝播はメモリの上でします (ファイルは書きません)。そのため木ごとの局面を全部メモリに持ちます (付けないときは木を読むたびにまとめ、木どうしで重なる局面を捨てます。`--journal` で照合する指紋の無い木だけは、手ごとの `cond` を決めるまで木ごとの局面も持ちます)。登録が書き換えるのは木にある局面の行だけなので、試行ではその行だけを登録し直し、ほかの局面は最初に 1 回だけ伝播用の形にしたものを使います。元データと木の全局面について、局面の読み込みと手を指した後の局面も最初に 1 回だけ求め、試行の伝播で使い回します。足した局面の SFEN キーを `OUT` に 1 行ずつ書き (`--skip-keys` と同じ形。足す局面が無ければ空のファイル。既にあるファイルは上書きし、`--apply` の無い確認だけの実行でも書きます)、木ごとの検査で止まった木の本数と検査時間、木ごとの絞り込み・全部の木の絞り込みの試行数と時間、足した局面と、最後に足した局面の数 (木ごとの段とその後の巡の内訳)・試行の回数 (うち軽い検査の回数)・かかった時間を標準エラーに出します。続く登録の集計・食い違いの一覧・`--apply` の書き換えは、`--skip-keys` と足した局面を合わせて除いた結果です。次の版では `OUT` の行を `--skip-keys` のファイルに足してください。

木ごとの検査と局面の探索、全部の木の絞り込みは `--auto-skip-flip-jobs <N>` (既定 4、1 以上、`--auto-skip-flip` が必要) 本まで並列に回します。1 なら逐次です。1 本の木の探索は逐次のままです。足したキーの一覧と、原因の木・候補数・追加キーのログは並列の実行順にも N にもよらず決まります (木ごとの段は木の入力順、全部の木の絞り込みは候補のキーの順)。登録・伝播内部の警告や通知は試行中に出るため、並列時は混ざることがあります。反転キー以外のエラーも木の入力順で最初の 1 件を表示し、全試行の件数を集計します。試行内部のグラフ構築・応手補完も同じ rayon pool を使います。pool の並列度は通常の rayon の並列度と N の大きい方とし、同時に回す試行の数だけを N 以下に抑えます。試行ごとに別の pool を作らないため、内部の並列度が N 倍にはなりません (通常の global pool は別に残ります)。共有する元データ・木・使い回す局面の表に加え、登録後の全局面の写し・伝播グラフなどの試行ごとの作業メモリが必要です。同時に回す試行の分だけ増えるため、メモリは 1 試行分 × N を目安に見積もってください。

木ごとの段は `--auto-skip-flip-rounds` に数えません。その後の足し直しは `--auto-skip-flip-rounds` (既定 10) 回までで、0 なら木ごとの段も行わず、使い切っても止まるなら `OUT` に見つけた局面だけを書き、食い違いの一覧も元データも書かずにエラーで止まります。全部の木の登録が反転キー以外の理由 (反転キーで合流した向きに破れる局面の無い保証検査の失敗など) で止まったときも、そこでエラーで止まります。main を替えるかを決める登録の中の伝播 (`--switch-rule`) が反転キーで止まったときも、反転キーで止まった組として扱います。元の検査 1 回は登録 (`--switch-rule` の伝播を含む) と伝播 1 回ぶん、軽い検査 1 回は伝播 1 回ぶんの時間がかかります。所要時間は木ごとの試行数の偏り、N、CPU とメモリの空きに依存します。付けないときは検査せず、今までどおり登録します。

探した後は全部の木を全行で登録し直し、その元データが同じ伝播で通ることを、探す間に使い回した表に頼らずに確かめてから書き出します。ここで止まったときは `OUT` だけが残り、食い違いの一覧も元データも書きません。探す途中の軽い検査は余分な局面を含む組を選ぶことがあり、見つけた組が最小とは限りません。

元データの表は `key ply move role source evals nodes cond value_kind lineage tier since note` の 13 列 (見出し行つき) です。`key` は SFEN の盤・手番・持ち駒、`role` は `main` (局面ごとにちょうど 1 つ) / `alt` / `bench` (控え、指さない手) / `record` (指さない手)、`tier` は `curated` / `wide`、`evals` は手番の側から見た値 (カンマ区切りで複数可) です。

`cond` は `registration_status.json` の `fingerprint` から決めます。指紋の無い木には `--journal` を指定できます。候補の台帳は `--journal` を繰り返して全て渡してください。serve が動いている台帳も渡せます (lock を取らずに読み、末尾の書きかけの行は無視します)。読み始めた後の追記は照合対象に含めません。`d<段>.jsonl` の全ての読みを key・nodes_limit・time_limit_ms・実際の nodes・bestmove・MultiPV の手と cp と depth (順位を含む) で照合し、threads・hash・draw も候補の settings と一致する場合だけ候補に残します。読みごとに、一致した指紋がちょうど 1 つならその指紋に決まり、見つからない読みと複数の指紋に一致する読みは決まりません。全ての読みが同じ指紋に決まった木は、全部の手がその条件です。`--journal` を渡さない指紋の無い木と、読みの無い木は、全部の手が `unknown` です。

読みの条件が 1 つに決まらない木 (違う条件の読みが混ざる木、決まらない読みがある木) では、`cond` を手ごとに決めます。

- 直接の読みの手 (`value_kind` が `single`) は、その局面の読みの条件です。値はその読みの値そのものです。
- 木の中で先の局面を読んだ手 (`tree:K`) は、行き先の局面から同じ木の中を辿れる読みを全部見ます (行き先の局面自身の読みを含み、手を指す局面の読みは含みません)。伝播は行き先の全部の手の値から 1 位を選ぶので、値の来た 1 本の手順だけでなく、行き先から辿れる読みを全部数えます。全部が同じ条件ならその名前、違う条件が 2 つ以上あれば `mixed` です。条件の決まらない読み、値の来た読みを辿れない手 (`value_kind` が `unknown` の手)、循環 (値が辿る手順で変わる) が混ざるときは、違う条件が 2 つ以上見つかれば `mixed`、そうでなければ `unknown` です。
- 木の中で先を確かめられない手 (`unknown`) は `unknown` です。

台帳の行の指紋をそのまま使うので、台帳の側で条件の印が付け替わっている読みは、付け替わった条件で書きます。

手ごとに決めた条件名と `mixed` は、既にある行の `cond` を上書きします。値とノード数が同じで既にある行に条件名があっても、手ごとの `cond` が別の条件名か `mixed` なら替わります (木全体を `unknown` にしていたときは既知の名前が残っていました)。手ごとの `cond` が `unknown` のときは、下の規則どおり既知の名前を残します。

1 スレッドでノード数で止める読みはほぼ決定的なので、同じソースを別の機械で build した条件の台帳を 1 本だけ渡すと、その台帳の条件に決まることがあります。読みの一致だけでは実行した機械やバイナリを特定できません。候補の台帳は全部渡してください。各台帳を 1 回だけ読み、全ての木を突き合わせます。

`--schema` があれば指紋に対応する conditions.tsv の name を使い、対応がなければ表への追加を促して失敗します。schema がなければ指紋の先頭 8 文字です。1 回の実行中に先頭 8 文字が同じ別の指紋を条件名に使おうとするとエラーになります。`--schema` の conditions.tsv で別の名前を付けてください。手ごとに決めるときは、木の読みが一致した指紋の全部に名前が要ります (足りなければ、木の出力先と指紋を付けたエラーで止まります)。stdout に `読みが 1 つの条件に決まらない木: N (登録に使う局面の手の cond: 条件名 A / mixed B / unknown C)` を出します。A・B・C は、その木のうち登録に使う局面 (`--skip-keys` と、同じ局面が重なって使わない木の局面を除く) の手の数です。`--journal` を渡さなければ A・B は 0 です。

`value_kind` は、その手の行き先が同じ木の `node_moves.tsv` にある場合、`expanded` によらず `tree:K` です。K は行き先の局面の通常区間の残り段数 + 1 (`remaining + 1`)。延長区間の子も TSV にあれば `tree:1` となり、`single` にはなりません。行き先の key は negamax と同じ規則 (指した後の SFEN から手数を除く、先後反転はしない) で求めます。`expanded=1` でも行き先が TSV にない場合や、`d*.jsonl` にだけある局面 (勝ち宣言の葉や辺で届かない局面など) に合流する場合は、残り段数を確かめられないので `unknown` にします。読みの一覧 (`d*.jsonl`) がない木も、行き先が TSV になければ合流の有無を確かめられないため `unknown` です。それ以外は `single` です。古い木の出力にも同じ判定を使い、TSV の書式と `expanded` の意味は変えません。K は残り段数の目安で、循環や最善手順の長さではありません。新しい行の lineage は空です。更新を許す source は schema の replaceable=1、schema を省くと `read`・`ext` です。

規則 (局面ごと、先手・後手の手番の区別なし):

- 局面の値によらず登録します。各局面の main は伝播後の値の 1 位 (伸ばしていない手は 直接の読みで比べる)、alt は main との差が `--alt-gap` 未満の手です。`record` の手は足さず、次の手を使います。`bench` (控え) 自身の source が schema で置換可能で、木の 1 位か、1 位との差が `--alt-gap` 未満なら alt に戻します。1 位なら既存の alt と同じ条件で main にでき、置換可能な source の評価値も更新します。main が無い局面でも、復帰した 1 位の控えを main にし、note に main への復帰と記します。この手は main の追加数には含めず、復帰数に数えます。curated の main がない局面の curated の控えは、`--replace-curated` の有無によらず復帰・昇格の候補から除き、「curated の main が無い控え」として別集計します。source が置換不可の控えは候補から除外して変更せず、「保護された控え」として別集計します。集計に「bench から戻した手」も出します。`borrow value` は控えを復帰・main 昇格させず、控えの行を変更しません。控えの復帰は `tree register` と `master audit --revive-bench` で行います。
- 元データに main の無い局面には、`source=read`・`tier=wide` の行で main と alt を足します。
- `--bench-expanded` を付けると、木の中で先の局面を読んだ手 (`value_kind` が `tree:K`、行き先が同じ木の `node_moves.tsv` にある手) は、木の 1 位との差が `--alt-gap` 以上でも `bench` (控え) の行で足します (`source=read`・`tier=wide`、`evals`・`nodes`・`cond`・`value_kind` は木の値、note は `木で先を読んだ手。伝播後で 1 位との差 N`)。省くと、先を読んだ手でも差が `--alt-gap` 以上なら行にしません。差だけで行を落とすと、その手の先の局面が元データにあっても手前の局面とつながらず、後から先を深く読んだ値が手前に伝わらないためです (控えの行を伝播に使うのは `master audit --opp-bench`)。足すのはその局面に行の無い手だけで、既にある行 (main・alt・bench・record) の役割は変えません。`curated` の局面にも `wide` の控えとして足します。`--skip-keys` の局面と、木の手から外した不成には足しません。直接の読みの手 (`single`) と、先を確かめられない手 (`unknown`) は、この指定では足しません (`--bench-single`)。足した控えは指さない手で、次の登録で差が `--alt-gap` 未満になれば上の規則で alt に戻ります。版の手順で `master audit --revive-bench` と併用すると、差が `--alt-gap` 以上 `--demote-line` 未満で値が `--bad-eval` より上の手はその版の点検で alt になり、指し得る手になります (元データは先後で共用なので、その局面の手番の側の手として)。差が `--demote-line` 以上の手は bench のまま残り、相手の手番では `master audit --opp-bench` で伝播に使います。複数の木で同じ局面が重なると 1 本の木の手だけを使うので (下の `remaining` の規則)、採られなかった木だけが先を読んだ手は控えになりません。行き先の局面を `--skip-keys`・`--auto-skip-flip` で除いた控えは、先の局面が登録されないので値が登録時のまま残ります。集計に「先を読んだ手を bench で足した手」を手番別に出します。
- `--bench-single` を付けると、直接の読みの手 (`value_kind` が `single`、伸ばしていない MultiPV の手) と、木の中で先を確かめられない手 (`unknown`。行き先が同じ木の `node_moves.tsv` に無いだけで、木が実際には先を読んだ手も含みます) も、木の 1 位との差が `--alt-gap` 以上なら `bench` の行で足します (値・`cond`・`value_kind` は木の値のまま、note は `木の 直接の読みの手。伝播後で 1 位との差 N` か `木の中で先を確かめられない手。伝播後で 1 位との差 N`)。元データで「読んだが悪かった手」(行があり値を持つ) と「読んでいない手」(行が無い) を見分けるための指定です。`--bench-expanded` とは独立で、両方付けると木が読んだ手は全部が行になります。足す手の条件 (行の無い手だけ、`--skip-keys`・不成・`curated` の扱い)、次の登録や `master audit --revive-bench` で alt に戻る条件、複数の木が重なる局面の制限は `--bench-expanded` と同じです。差が `--alt-gap` 以上 `--demote-line` 未満で値が `--bad-eval` より上の手は `--revive-bench` を通すと alt になるので、版の手順で併用すると alt にする線は実質 `--demote-line` になり、切り替え用の書き出しで指し得る手と、循環の検査の対象が増えます。局面ごとに MultiPV の数だけ行が増えます。`--bench-expanded`・`--bench-single` の控えが `master audit --revive-bench` で alt に戻ると、反転キーで合流する局面が新しく出て `master cycles` が止まることがあります (`--auto-skip-flip` が検査するのは登録直後の元データで、点検で alt が増えた後の元データではありません)。集計に「直接の読みの手・先を確かめられない手を bench で足した手」を手番別に出します。
- 登録の前に、元データの main・alt のうち成れる角・飛・歩の不成を `record` にし (下の「成れる角・飛・歩の不成」)、木の手からも外します。木の手から外した数と合わせて stderr に出します。
- 元データの main が木の 1 位と違うとき、その main が読みから作った行 (schema の replaceable=1、schema 省略時は `read`・`ext`) で、局面に `curated` の行が無ければ、木の 1 位を main にし、元の main を alt に残します。それ以外 (`replaceable=0` の source (schema 省略時は `read`・`ext` 以外) の main、`curated` の局面) は main を残し、木の 1 位を alt で足して `--conflicts` の一覧に出します。`--replace-curated` を付けると、`curated` の局面でも main の source が置き換えてよいものなら木の 1 位を main にします。元の main は alt にして `tier=wide` に移し、新しい main は元の main の `tier` を引き継ぎ、局面の `curated` の main を 1 つに保ちます (新しい main の行き先に `curated` の行が無ければ、丁寧な定跡の書き出しはそこで終わります)。元の main の note に `(curated から wide)` を足し、集計に curated の main を替えた局面の数を出します。`record` の行と、置き換えない source の main はこの指定でも替えません。
- main を替える前に、仮に登録した元データを `master audit` と同じ伝播 (`--bridge-replies`・`--draw-value-black`・`--draw-value-white` は `master audit` の同じ名前の指定と同じ意味) で解き、元の main と木の 1 位の伝播後の値を比べます。元の main が `--keep-line` (既定 20、0 で比べない) 以上上回り、元の main の値が `--keep-min-depth` (既定 1) 局面以上先の読みから来ていれば、main を替えずに木の 1 位を alt で足し、`--conflicts` の一覧に出します。木は根の局面から読むので、元の main の先にある元データの深い読みが入らず、木の値だけで比べると深い値を浅い値で替えることがあるためです。登録後の元データで比べるので、木が元の main の先を読み直した分は値に入り、続く `master audit` が見る値とも揃います (版の手順の `master audit` と同じ `--bridge-replies`・千日手の値を渡してください)。`--keep-line` を `master audit --line` より小さくするのは、`audit` が戻さない差の局面を拾うためです。`--keep-min-depth 1` は、元の main の値が、その手の 直接の読みのまま (元データに先の局面が無いか、補った局面で定跡に無い応手が最善) のときは残しません。段数は、手の行き先から最善の手を辿り、読みの値で止まるまでの局面の数です (循環に入ったらそこまで)。元の main か木の 1 位の値が分からない (読みの値も先の局面の値も無い) 局面は比べずに替えます。比べる伝播は `master audit --opp-records` のように相手の record を使うことはしません。`--opp-bench` を付けると、`master audit --opp-bench` と同じく、相手の手番の局面で読みの値のある bench (この登録で足す控えを含む) を相手の手として使います (版の手順の `master audit` に `--opp-bench` を渡すなら、登録にも渡して値を揃えます)。`--with-bench` を付けると、`master audit --with-bench` と同じく bench を両方の手番で使い、1 つのグラフで解きます (`--opp-bench` とは併用不可。`master audit` に `--with-bench` を渡すなら、登録にも渡します)。元の main が木の読み (MultiPV) に入っていないかどうかでは比べ方を変えません (一覧の `main_tree_value` が `-` の局面がそれです)。集計の「食い違い」に、元の main の値が上なので残した局面 (`--switch-rule propagated` では残した全局面) の数を添えます。
- `--switch-rule propagated` では `--keep-line`・`--keep-min-depth` を使わず (指定すると止まります)、同じ伝播の値で `master audit --switch-rule propagated` と同じ規則で決めます。木の 1 位の値が手の先の局面の値から来ていて、元の main を 1 でも上回るときに替えます (元の main の値の出所は問いません)。同じ値か元の main が上なら残します。木の 1 位の値が 1 段 (元データに手の先の局面が無いか、補った局面で定跡に無い応手が最善) なら、直接の読みは過大なことがあるので替えません。残した局面は `--conflicts` の一覧に `reason=keep` で出します (段数 0 の側が 直接の読み)。`--single-enqueue-out` を渡すと、直接の読みの手を伸ばす木の行を書きます (形と `--exclude-queue` の除外は `master audit --single-enqueue-out` と同じで、木の 1 位が元の main を上回る差の大きい順に並べます。`--walk-table`・`--single-min-weight`・`--single-priority-band` を渡すと、同じ辿りの重みで並べ、下限で落とし、priority を付けます)。値の分からない手の局面は今までどおり替えます。
- 一覧の列は `key ply side main main_source main_tier main_tree_value tree_best tree_value tree reason main_value main_depth best_value best_depth gap main_value_black best_value_black` です。`reason` は、元の main の値が上なので残した局面 (`--switch-rule propagated` では同じ値の局面と、木の 1 位の値が 1 段なので残した局面も) が `keep`、source・curated で替えなかった局面が `protected` です。`main_value`・`best_value` は上の伝播後の値 (手番の側から)、`main_depth`・`best_depth` はその段数、`gap` は `main_value − best_value`、`*_black` は評価値です。`protected` の局面ではこれらの列は `-` です。`main_tree_value`・`tree_value` は木の値 (手番の側から) で、`main_tree_value` は元の main が木の読みに無ければ `-` です。
- 更新を許す source の main・alt の行で木に値のある手は、`evals`・`nodes`・`cond`・`value_kind` を木の値に更新します。`evals`・`nodes` がともに同じなら、既知の `cond` や `value_kind` を `unknown` へ下げず、それぞれ元の情報を保持します。別の既知の条件や値の付き方への変更は更新します。値またはノード数が変わるときは、元の情報を引き継ぎません。
- 同じ局面が複数の木にあるときは、`remaining` の大きい (通常区間の残り段数が多い) 木を使い、同じなら先に渡した木を使います。
- 結果は局面・役割 (main・alt・bench・record の順)・手の順に並べ、局面ごとに main がちょうど 1 つ (`curated` の行だけでも 1 つ) で、同じ手の行が重ならないことを確かめてから書きます。

### `tree inventory`: 登録していない読み終わった木の一覧

**`tree inventory` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--root DIR` | 必須 | 木の出力先を探す根。この下の registration_status.json を持つディレクトリを出力先として数える (繰り返し指定)（繰り返し可） |
| `--registered FILE` | — | 登録済みの出力先を 1 行に 1 つ書いたファイル。リンクや別名を解決した実体のパスで照合する |
| `--excluded-readings FILE` | — | 外した読みの一覧 (JSON Lines)。key・nodes・sec が全部一致する読みを持つ木を外す |
| `--exclude-prefix PREFIX` | — | 木の id がこの接頭辞で始まる出力先を外す (繰り返し指定)（繰り返し可） |
| `--keep-depth0` | off | 根の局面しか読んでいない木 (d1.jsonl が無い) も候補に残す |
| `--keep-depth0-id ID` | — | この id の木だけは根の局面しか読んでいなくても候補に残す (繰り返し指定)（繰り返し可） |
| `--validate-registration` | off | 登録と同じ処理で木ごとに読みと手を復元し、不正な木を外す |
| `--out FILE` | 必須 | 登録に渡す出力先の一覧 (1 行に 1 つ) の書き出し先 |
| `--table FILE` | 必須 | 全部の出力先の判定の表 (TSV) の書き出し先 |

```bash
book_mine tree inventory --root <木の出力の根>... --out candidates.txt --table inventory.tsv \
  [--registered registered.txt] [--excluded-readings excluded.jsonl] [--exclude-prefix <id の接頭辞>]... [--keep-depth0] [--keep-depth0-id <id>]... [--validate-registration]
book_mine tree register ... $(cat candidates.txt)
```

`--root` (繰り返し指定) の下を辿り、`registration_status.json` を持つディレクトリを木の出力先 (`tree register` に渡す単位) として数えます。出力先そのものを `--root` に渡しても構いません。出力先の中は辿らず、シンボリックリンクも辿りません。同じ実体の出力先が複数の根から見つかったら 1 回だけ数えます。同じ木を別の場所に写したもの (回収の写しと保管用の写しなど) は実体が別なので別の出力先として数えますが、下の `registered-copy`・`duplicate` の判定で候補から外します。出力先のファイルは読むだけで、lock も取りません (読んでいる途中に `tree replay` が書き換えた出力先は、`tree register` が lock を取って確かめ直します)。

出力先ごとに次の順で確かめ、最初に当たった判定を付けます (`registered-copy`・`compare-failed`・`duplicate` は、他の判定で候補に残った出力先だけを最後に確かめます)。

| 判定 | 条件 | 表の `detail` |
|---|---|---|
| `registered` | `--registered` の一覧にある | |
| `bad-status-json` | `registration_status.json` を JSON として読めない | エラー |
| `not-ready` | `registration_status.json` の `ready` が true でない | |
| `status:<語>` | `STATUS` が `DONE` (`tree register` が受け付ける内容) でない。`<語>` は `STATUS` の先頭の語で、ファイルが無ければ空 | `STATUS` の内容 |
| `no-node-moves` | `node_moves.tsv` が無い | |
| `prefix` | 木の id が `--exclude-prefix` のどれかで始まる | 当たった接頭辞 |
| `depth0` | `d1.jsonl` が無い (根の局面しか読んでいない)。`--keep-depth0` を付けるとこの判定をせず候補に残す。`--keep-depth0-id` で指定した id の木だけを候補に残すこともできる | |
| `invalid-registration` | `--validate-registration` を指定し、登録と同じ処理で読みや手を復元できなかった木。ほかの候補の検査は続ける | 読み込みエラー |
| `bad-readings` | `--excluded-readings` の照合で `d<段>.jsonl` に読めない行がある (読めない行を飛ばすと外した読みを見落とすので候補にしない) | ファイル・行番号とエラー |
| `excluded-reading` | `--excluded-readings` の読みそのものを含む | `matched=<一致した行数> readings=<木の読みの行数>` |
| `registered-copy` | id・own・世代が同じ `registered` の出力先と内容が同じ | その登録済みの出力先 |
| `compare-failed` | id・own・世代が同じ登録済みの出力先と内容を比べられなかった (どちらかの `d<段>.jsonl`・`node_moves.tsv` が無い・読めない) | 相手の出力先とエラー |
| `duplicate` | id・own・世代が同じで、パスの順で先の候補と内容が同じ | 候補に残した出力先 |
| `candidate` | 上のどれでもない | `--excluded-readings` があれば `matched=0 readings=<行数>`。id・own・世代が同じで内容の違う登録済みの出力先か候補があれば `differs-from=<その出力先>` |

`--registered` は登録済みの出力先を 1 行に 1 つ書いたテキストです (空行は無視)。一覧の行も見つけた出力先も、シンボリックリンクや別名を解決した実体のパスにしてから比べるので、同じ場所を別の書き方で指していても一致します。stdout の「登録済みの一覧のうち根の下に無かったパス」は、もう無いパスと、どの根の下でも見つからなかったパスの数です (一覧の書き間違いや、渡し忘れた根の目安)。

`--excluded-readings` は外した読みの一覧 (JSON Lines) で、各行の `key` (SFEN の盤・手番・持ち駒。木の読みと同じ表記の文字列で比べる)・`nodes`・`sec` を使います (`ply` など他の欄は無視、空行は無視、3 つの欄が欠けた行はエラー)。木の `d<段>.jsonl` に **key・nodes・sec が全部一致する行** が 1 つでもある木だけを外します。同じ局面を後で読み直した行は nodes・sec が違うので一致せず、その値で作った木は候補に残ります。`sec` は両方を JSON の数値 (倍精度) として読んだ値が等しいかで比べるので、`2320.998829311` と `2.320998829311e3` のような表記の違いは一致し、表示の桁を丸めた値は一致しません。`0.0` と `-0.0` は等しいものとして扱います。実際に探索した `nodes` が記録されていない読み (`nodes` が null) は一致しません。

照合では、候補の木の読みと一覧の行をそれぞれ key・nodes・sec の SHA-256 の先頭 16 バイトにし、この 128 bit の一致で判定します (元の値の比べ直しはしません)。木の読みの側は 1 行 20 バイトの一時ファイル (`--table` と同じディレクトリに作り、終わると消える) に並べ、一覧は 262,144 行 (約 4 MiB) ずつ表に載せて一時ファイルを 1 回ずつ走査します。メモリは一覧の行数にも木の読みの行数にも比例せず、出力先の数 (パスと判定の 1 行ぶん) にだけ比例します。一覧が 262,144 行以下なら走査は 1 回です。

写しの判定 (`registered-copy`・`duplicate`) は、id・own・世代が同じ出力先が複数あり、その中に候補があるときだけ、候補と登録済みの出力先の `d<段>.jsonl` と `node_moves.tsv` (ファイル名と内容) の SHA-256 を比べます。id・own・世代だけでは同じ木とみなしません。同じ名前で読み直した木は内容が違うので、それぞれそのまま判定し、候補に残るときは `detail` に `differs-from=` で相手の出力先を書きます。比べる側のどちらかで `node_moves.tsv` か全部の `d<段>.jsonl` が無い・読めないときは、内容が違うとは決めず、候補を `compare-failed` にして登録に渡しません (同じ内容の登録済みの出力先が他にあれば `registered-copy`)。id・own・世代を取れない出力先 (下の `-`) は写しの判定をしません。

木の id・own・世代は、出力先の実体のパスの末尾 `<id>/<own>/g<世代>` から取ります。末尾が `g<数字>` でない出力先は 3 つとも `-` で、`--exclude-prefix` には当たりません。

出力:

- `--out`: `candidate` の出力先を 1 行に 1 つ、パスの順で書きます。出力 (`--out`・`--table`) は `--root` の外に置きます。`--root` の下を指すとき (リンク越しの別名を含む。木の読みや `node_moves.tsv` を上書きしないため)、`--out` と `--table` が同じファイルを指すとき (相対パスと絶対パス、リンク越しの別名を含む)、`--registered`・`--excluded-readings` のファイルを指すときは、何も書かずに止まります。`--root` に渡した書き方に続くパスなので、そのまま `tree register` の引数にできます。
- `--table`: 全部の出力先を 1 行ずつ、パスの順に並べた TSV (見出し行つき) です。列は `tree` (出力先)・`id`・`own`・`generation`・`place`・`verdict`・`detail`。`place` は根から `<id>/<own>/g<世代>` の手前までの相対パス (無ければ `-`) で、複数の台の写しを 1 つの根の下に並べたときに台を見分けられます。候補から外れた出力先とその理由は必ずこの表に残ります。
- stdout: 出力先の総数と、判定ごとの件数。

## `master validate`: 元データの全件検査

**`master validate` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データの表 (TSV) |
| `--schema PATH` | — | 語彙と読み条件の表を置いたディレクトリ |

```bash
book_mine master validate --master moves.tsv
```

`--master` は必須です。入力を変更せず、次の 13 列をこの順で持つ TSV を検査します。
局面ごとの合法手の検査には専用のスレッドプールを使い、誤りは入力の行番号順に報告します。
`master validate`・`add`・`add-reads`・`hold-early` の局面検査のスレッド数は、正の整数で指定した
`RAYON_NUM_THREADS` の値です。有効な指定がなければ、利用可能な論理 CPU 数と 16 の小さい方を使います。
`RAYON_NUM_THREADS=1` の場合は逐次で検査します。プールを作れない場合は標準エラーに 1 行出し、逐次で検査します。
`master export` の検査には `--threads` が適用されます。

```text
key ply move role source evals nodes cond value_kind lineage tier since note
```

- 見出しの完全一致、各行の列数、1 行以上の手があること。区切りはタブ、行末は LF または CRLF です。セル内のタブ・CR・LF は使えません。
- `since` が空白だけでないこと、同じ `key` と `move` の重複がないこと。
- `role` は `main` / `alt` / `bench` (控え、指さない手) / `record`、`tier` は `curated` / `wide`。
- `ply` は空か ASCII の 10 進数字だけ。手番との偶奇 (先手番は奇数、後手番は偶数) は `master validate` では検査しません (既存の元データを読む道具を止めないため)。新しく入る行は、`tree register` (木の `node_moves.tsv`)・`borrow value`・`master add` (追加・置き換える行) で、空でない手数が 1 以上で手番と偶奇が合うことを検査し、合わなければ止めます。`evals` は空かカンマ区切りの整数です。先頭の `+` (例 `+5`) も受け付けます。各値と加算途中の合計は i64、偶数丸めした平均は i32 の範囲が必要です。小数・指数表記・値の前後の空白・空の要素は使えません。`bench`・`record` の行も検査します。
- 局面に `main` / `alt` がある場合、`main` がちょうど 1 行あること。全行と `curated` の行だけでそれぞれ検査します。指さない手 (`bench`・`record`) だけの局面も受け付けます。
- `key` は両玉を 1 枚ずつ含む SFEN の盤面・手番・持ち駒の 3 フィールドで、読み込んだ局面を書き出した正規形と一致すること。
- `move` はその局面の合法手を表す USI 文字列であること (`bench`・`record` も検査します)。
- `main`・`alt` の `move` が成れる角・飛・歩の不成でないこと (下の「成れる角・飛・歩の不成」)。誤りとして報告するので、残っていれば `master audit --apply` で `record` にしてから検査し直します。

`--schema` を省いた場合は語彙を検査しません。誤りがあれば、検出した誤りをすべて行番号順に stderr に出し、終了コードは非 0 になります。局面単位の誤りには、その局面が最初に現れた行番号を付けます。UTF-8 ではない行は行番号つきで報告し、次の行の検査を続けます。列数が不正な行は、セルを確定できないため行の内容の検査を省きます。局面を読み込めない場合は、その局面の合法手検査を省きます。

誤りが無ければ、局面数・手の数、tier ごとの局面数と手の数、role ごとの行数、入力に現れた source ごとの行数を stdout に出し、終了コード 0 で終わります。同じ局面が両方の tier にあれば、それぞれの局面数に数えます。評価値の検査は `master audit` などの読み込み側と同じ規則です。

### 成れる角・飛・歩の不成

角・飛・歩 (先手・後手とも) の不成のうち、同じ移動の成る手も合法な手は、元データの `main`・`alt` にしません (`record` なら置けます)。探索の手の生成はこの不成を作らないので読みからは出ず、成った場合と比べて得になる局面もほぼありません。歩の一段目 (後手は九段目) のように不成が反則の所は合法手でないので対象外、桂・銀・香の不成と、成った駒の手も対象外です。

`master audit` (元データを読むどの実行でも) と `tree register` は、この手の行を `record` にして (行は消さず、note に `<since>: 成れる角・飛・歩の不成なので main から record` などを足す) から処理します。`--apply` が無ければ元データは書き換えません。`main` を `record` にした局面は、残る `main`・`alt` のうち、curated の手が残っていればその中から、合法な手、`evals` の平均の分かる手、その値の高い手、元データの順の先を `main` にします (`master cycles` の替わりの main と同じ順。値は伝播前の値なので、`master audit` はこの後の点検で main をさらに替えることがあります)。手が残らなければ、その局面は指さない手だけの局面になります。`master audit --revive-bench` は、この手の `bench` を alt に戻しません。record にした行の数 (先手番・後手番)、うち main の数、main を選び直した局面、手が残らない局面を stderr に出します。`borrow value` は、大きい定跡から登録する両手番の手からこの手を外し、外した数を stderr に出します。

### 元データの schema

古い 11 列の見出しは移行が必要というエラーになります。旧書式を読むモードはありません。
新しい列の構造は全ての読み込み・書き込みで検査します。

| 列 | 意味と規則 |
|---|---|
| `cond` | evals が空なら空。それ以外は `[A-Za-z0-9._-]+` の条件名、`unknown` (確定できない)、`mixed` (異なる条件が混ざったと確認済み) |
| `value_kind` | evals が空なら空。それ以外は `single` (evals は 1 個)、`mean:N` (N≥2、evals は N 個)、`tree:K` (K≥1、evals は 1 個)、`unknown` (個数を問わない)。N・K は ASCII の十進数字 |
| `lineage` | 空、または `<種類>:<名前>` のカンマ区切り。種類は `[a-z][a-z0-9_-]*`。名前は空でなく、カンマ・タブ・改行・空白を含まない |
| `nodes` | 読みのノード数の目安。cond がノード停止なら要求した上限、時間停止なら実測の丸め。複数回で異なる場合は最大。cond が unknown / mixed なら意味も不明な参考値。書式の検査は行わない |

`master validate`・`export`・`add`・`add-reads`・`hold-early`・`close-alternatives`・`tree register`・`borrow value` は
`--schema <dir>` を受け取ります。指定したディレクトリには次の全ての TSV が必要です。
見出しは以下の順 (区切りはタブ)。行順を保ち、各表の最初の列の重複を拒否します。

| 表 | 見出し |
|---|---|
| `sources.tsv` | `source description replaceable` |
| `conditions.tsv` | `name fingerprint stop nodes_counting threads hash_mb multipv draw_black draw_white engine_sha256 eval machine note` |
| `lineage_kinds.tsv` | `kind description` |

sources の source と description は空不可。replaceable は `0` / `1` で、`1` は読みから作られ、
木の結果で main と評価値を更新してよい source です (curated の main を保護する規則は別に適用)。
conditions の name は cond の条件名の構造を満たし、予約値 unknown / mixed は使えません。
fingerprint は空 (指紋の無い古い条件) か 64 桁の十六進です。空でない指紋は大文字・小文字を区別せず重複不可。
他の列は不明なら空にできます。lineage_kinds の kind は lineage の種類の構造に従います。

schema 指定時は、source・cond の名前・lineage の種類が対応する表にあることを検査します。
省略時は語彙の照合だけを省き、構造の検査は行います。指定された dir や表の欠落・不正を
既定値で補うことはありません。読み由来として更新できる既定の source は `read`・`ext` です。

```bash
book_mine master validate --master moves.tsv --schema schema
```

## `master add`: 元データへの行の追加と置換

**`master add` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データの表 |
| `--add PATH` | — | 追加・置換する行の表 (同じ 13 列)（--line を省くと必須） |
| `--line VALUE` | — | 固定の行を作る平手からの USI 手順（--add・--replace と併用不可、--from・--to・--source・--since・--note・--schema が必要） |
| `--from N` | — | 追加区間の最初の手数 (初手は 1)（--line が必要） |
| `--to N` | — | 追加区間の最後の手数 (この手を含む)（--line が必要） |
| `--source VALUE` | — | 固定行の source (sources.tsv の語彙)（--line が必要） |
| `--since VALUE` | — | 固定行の since（--line が必要） |
| `--note VALUE` | — | 固定行の note（--line が必要） |
| `--apply` | off | 検査後に元データを書き換える |
| `--replace` | off | 同じ局面と手の既存行を全列置き換える |
| `--schema PATH` | — | source・読み条件・lineage の種類の表を置いたディレクトリ |

### 追加表から追加・置換する

```bash
book_mine master add --master moves.tsv --add add.tsv
book_mine master add --master moves.tsv --add add.tsv --apply --schema schema
book_mine master add --master moves.tsv --add replacements.tsv --replace --apply
```

`--master` と `--add` は同じ 13 列の TSV です。同じ `(key, move)` が既にあれば追加を省き、
role・tier・source に差があれば `skipped conflict: ...` に列ごとの差を出します。
追加表の中の `(key, move)` の重複は、既存行と一致する場合もエラーです。
追加・置き換える行の空でない `ply` は、1 以上で手番と偶奇が合う必要があります (省く行は検査しません)。
元データと追加後の全体を `master validate` と同じ規則で検査し、検出した誤りをすべて報告します。
`--schema <dir>` があれば、[schema の 3 表](#元データの-schema)で source・cond・lineage の種類も検査します。

`--replace` は curated の行も全列置き換えます。古い表から作った置き換え表で新しい note や evals を上書きしないよう注意してください。
既存の `(key, move)` に一致する行が対象です。
新しい main の行と、元の main を alt にした行を同じ追加表に書くと、まとめて入れ替えられます。
一致した行の数を `replaced existing rows`、実際に値が変わった列の行数を `changed <列>: <数>` に出します。
tier が変わる行と、curated の行を置き換える場合は、
`replaced: <key> | <move>: <列>: <旧> -> <新>, ...` の形で各行の差も出します。
値が同じ行も置換数に含め、変化のない列は出しません。追加数には新しい行だけを数えます。

stdout には既存行の省略数、新しい局面と手の数、tier・role・source・since ごとの件数、
`added <tier>/<role>` を出します。source の集計は export と共通で、schema 指定時は sources.tsv の行順、
表に無い値はその後ろに辞書順で並べます。schema 省略時は出現した値の辞書順です。
行は key、role (main・alt・bench・record)、move の順で並べます。
既定は dry run で `OK (dry run): rows A -> B; no files written` と終わります。
`--apply` の場合だけ一時ファイルへ全行を書き、元データを置き換えて `applied: rows A -> B` と報告します。
検査に失敗したら書き換えません。元データと追加表が同じファイルなら、dry run でも拒否します。

### 平手からの手順を追加する

`--line` は、指定区間の手を評価値なしの `main`・`wide` として既存の元データに追加します。

```bash
book_mine master add --master moves.tsv --schema schema \
  --line "position startpos moves 7g7f 3c3d 2g2f" --from 2 --to 3 \
  --source pin --since 20261128-tag --note "固定手順"
```

例にある引数はすべて必須です。手順の先頭の `position` は省略できます。
`--from` と `--to` は両端を含む手の番号 (初手は 1) で、`1 ≤ from ≤ to ≤ 手順の長さ` の範囲を指定します。
`--source` は [schema の 3 表](#元データの-schema)のうち `sources.tsv` から選びます。
`--since` と `--note` には空文字列・タブ・改行を使えず、`--since` は空白のみも不可です。
`--line` は `--add`・`--replace` と併用できません。指定区間の外を含めて手順全体の合法性を検査し、追加前後の元データに `master validate` の規則を適用します。

直接キー (手数を除いた SFEN) が一致する行を調べ、行がなければ追加し、同じ手の `main` だけがあれば省きます。
同じ手でも別の role で登録されていたり、別の手が登録されていたりすれば、手番・手数と既存の手・role・evals を示して全体を中止します。
同じ直接キーが区間内で再び現れる場合も、先に追加候補とした行を含めて同じ規則で判定します。
手数・手ごとの判定と追加・省略・中止の件数を表示し、検査に通った追加行があり `--apply` を指定したときだけ保存します。追加行が 0 なら `--apply` でもファイルを書き直しません (`--add` は 0 行でも並べ直して書き直します)。

## `master hold-early`: 序盤の main の替わりを保留に戻す

**`master hold-early` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--before PATH` | 必須 | 版を作る前の元データ (13 列 TSV) |
| `--master PATH` | 必須 | 登録・監査後の元データ |
| `--below-ply N` | `20` | before の main の ply が N 未満の局面を対象にする |
| `--continuation N` | — | 旧手・新手の後で main がともに N 手以上続く局面は replace とし、新しい main を残す |
| `--deep-opp-freq PATH` | — | 相手のよくある応手も継続判定に含める頻度定跡 (YaneuraOu 形式 .db) |
| `--deep-min-games N` | `3` | 継続判定で辿る相手の手の count (局数) の下限（--deep-opp-freq が必要） |
| `--hold-keys PATH` | — | 分類によらず hold にする局面キー (1 行 1 キー) |
| `--schema PATH` | — | 他の master コマンドと同じ語彙・読み条件の表 |
| `--since VALUE` | 必須 | 書き戻す 2 行の note に付けるタグ |
| `--out PATH` | 必須 | 対象の変更と分類の一覧 TSV (既存なら置換) |
| `--apply` | off | 検査後、hold の局面だけ master に書き戻す |
| `--cuts-out PATH` | — | hold の局面の、継続が N 手に届かない枝の途切れた局面の一覧 TSV。`--continuation` が要る（--continuation が必要） |
| `--cuts-enqueue-out JSONL` | — | 途切れた局面を根にした `tree enqueue --from` の行（--continuation が必要） |
| `--cuts-depth N` | `6` | キューの行の段数 (0〜20)（--cuts-enqueue-out が必要） |
| `--cuts-priority N` | `100` | キューの行の priority の基準。順位 (0 始まり、99 で頭打ち) を足す（0〜999901、--cuts-enqueue-out が必要） |
| `--cuts-opp-n N` | — | 相手の候補手数（1〜8）。指定時だけキューの `opts.opp_n` に書く（`--cuts-enqueue-out` が必要） |
| `--cuts-stop CP` | — | 打ち切りに使う評価値の絶対値（1〜30000 CP）。指定時だけキューの `opts.stop` に書く（`--cuts-enqueue-out` が必要） |
| `--cuts-rounds N` | — | 読み直し回数（0〜10）。指定時だけキューの `opts.rounds` に書く（`--cuts-enqueue-out` が必要） |
| `--cuts-draw-black CP` | — | 先手番で循環に入る手の評価値（−30000〜30000 CP）。指定時だけキューの `opts.draw_black` に書く（`--cuts-enqueue-out` が必要） |
| `--cuts-draw-white CP` | — | 後手番で循環に入る手の評価値（−30000〜30000 CP）。指定時だけキューの `opts.draw_white` に書く（`--cuts-enqueue-out` が必要） |
| `--cuts-tag VALUE` | `held` | キューの行の id `<tag>_<根の手数>_<局面の hash>_<b\|w>` に入れる名前 ([A-Za-z0-9_-] の 1〜40 文字)（--cuts-enqueue-out が必要） |
| `--cuts-exclude-queue PATH` | — | 既存のキュー (JSON Lines)。`master walk --exclude-queue` と同じ除外で、同じ局面・同じ自分の側の木がある途切れはキューの行にしない（--cuts-enqueue-out が必要、繰り返し可） |

```bash
book_mine master hold-early --before before/moves.tsv --master moves.tsv \
  --since release-tag --out release.main_changes_held.tsv
book_mine master hold-early --before before/moves.tsv --master moves.tsv \
  --since release-tag --out release.main_changes_held.tsv --schema schema \
  --continuation 6 --hold-keys hold.keys --apply
book_mine master hold-early --before before/moves.tsv --master moves.tsv \
  --since release-tag --out release.main_changes_held.tsv --schema schema \
  --continuation 6 --deep-opp-freq strong.db --hold-keys hold.keys \
  --cuts-out release.held_cuts.tsv --cuts-enqueue-out release.held_cuts.jsonl \
  --cuts-exclude-queue targets.jsonl --apply
```

`tree register`・`master audit` の後で、版を作る前からある序盤の局面の main を戻し、
替わろうとした手と継続手数による分類を一覧にします。`--continuation` を省くと、対象をすべて保留します。
`master cycles --apply` より前 (`tree register`・`master audit --apply` の直後) に流します。cycles の後に流すと、
cycles が循環を塞ぐために外した手を main に戻すことがあります。

両方の表に main があり、その手が異なる局面だけを対象にします。before にない局面、
before の main の ply が空の局面は対象外です。既定では 19 手目までが対象で、20 手目は含みません。

頻度定跡を省略した場合の継続手数は、変更前の `--master` を使い、旧手・新手をそれぞれ指した後の局面から main を
辿って数えます。最初の旧手・新手自身は含まず、最大 60 手までです。盤・手番・持ち駒のキーを
そのまま照合し、手数は含めず、先後反転もしません。main がない局面か、すでに通った局面に戻ったところ (循環) で止まります (`master audit --deep-plies` と同じ扱い)。
`--continuation N` 指定時は両方が N 手以上なら `replace`、片方でも不足なら `hold` です。
N は非負整数で、0 ならすべて replace、頻度定跡なしでは 60 より大きければすべて hold になります。
`--deep-opp-freq` を渡すと、替わった局面の手番側を自分として、自分の手番では main だけ、
相手の手番では main と count が `--deep-min-games` 以上の全応手を辿り、最短の継続手数を使います。
相手の手を指した先に自分の main がなければ、その相手の 1 手分で止まります。循環はそこで止めます。
`--continuation N` の N 手で計数を打ち切り、省略時は 60 手まで数えます。
一覧の `old_depth`・`new_depth` もこの値です。頻度定跡は読み込み時に下限以上の手だけを残し、局面キーと指し手だけを保持します。
直接キーがなければ反転キーを検索して手を元の座標に戻します。元データのキーは反転しません。
標準出力の要約に使用した頻度定跡のパスを出します。
`--deep-min-games` の明示指定には `--deep-opp-freq` が必要です。根の手が非合法ならエラーとし、頻度定跡の非合法な応手はその手だけを飛ばします。

`--hold-keys` に含む局面はこの判定に優先して hold にします。空行と、前後の空白を除いた先頭が
`#` の行は無視します。ファイルにあるだけでは対象を増やさず、main が替わっていない局面には何もしません。
全対象の分類は書き戻し前に確定します。

hold で戻す手が master にあれば、読みの値などを保持して role を main、tier を before の main と
同じにします。なければ before の行を復元します。替わろうとした手の role は alt にし、
before の main が curated なら tier を wide にします。両行の note の末尾に
`<TAG>: 20 手目より前、読みが浅いので保留 (今の main)` を追記します
(既存 note との区切りは `; `、手数は `--below-ply` に従います)。since 列は変更しません。
replace の局面の行は変更しません。他の候補手の行も保持します。

### 継続が足りない枝の途切れ (`--cuts-out`・`--cuts-enqueue-out`)

hold を解くには、継続が足りない枝の先を木で読む必要があります。`--cuts-out` は、hold の局面ごとに、
旧手・新手のうち継続手数が N 未満の側について、最短の枝が途切れた局面を 1 行ずつ出します。
継続手数は上の分類と同じ計数で求めるので、`depth` は一覧の `old_depth`・`new_depth` と一致します。
最短の枝が複数あるときは、その局面で辿る手 (main と相手の応手) の USI の文字列の順で先の枝を選びます。
`--deep-opp-freq` なしでは計数が 60 手で止まり途切れを持たないので、`--continuation` は 60 以下にしてください (超えるとエラー)。
`--hold-keys` で hold にした局面でも、両方が N 手以上なら行を出しません。

| 列 | 意味 |
|---|---|
| `ply`・`side`・`key` | hold の局面の手数・手番・局面キー |
| `which`・`move` | 旧手 (`old`) か新手 (`new`) か、その手 |
| `depth` | その手の後に続いた手数 |
| `cut_ply`・`cut_key` | 途切れた局面の手数 (`ply` + 1 + 根の手の後の手の数) と局面キー |
| `stop` | 途切れた理由。`own` (自分の手番で main がない)、`opp` (相手の手番で main も辿る応手もない)、`cycle` (経路上の局面に戻った。`cut_key` は戻った先)、`illegal` (main が指せない)、`no_legal` (main がなく、辿る応手がどれも指せない) |
| `moves` | hold の局面から途切れた局面までの手順 (USI。旧手・新手を含む) |

`--cuts-enqueue-out` は、途切れた局面を根にした `tree enqueue --from` の行を書きます。`own` は hold の局面の手番の側で、
同じ (途切れた局面, `own`) は 1 行にまとめ、根の手数はそのうち最も小さい手数にします。`memo` に
`hold-early hold_ply=<最も小さい hold の局面の手数>` と、まとめた枝ごとの
`ply=<hold の局面の手数> key=<hold の局面キー> <old|new>=<手> depth=<続いた手数>` を `; ` 区切りで入れます。
行は hold の局面の手数・根の手数・局面キーの順に並べ、その順位を priority に足します。重みでの絞り込みはしません。
`--cuts-exclude-queue` で除いた組の数は標準出力に出します。`--apply` の有無によらず、どちらの出力も書き戻す前の元データで数えます。

一覧の列は `ply side key old_main old_source old_tier old_value_black new_main new_value_black old_depth new_depth class`
です (区切りはタブ、side は `b` / `w`)。既存の列順を保ち、末尾の 3 列に継続手数と分類を出します。
old 側は before、new 側は変更前の master から取り、ply・key の順に並べます。
値は evals の平均を既存の規則で偶数丸めし、後手番では符号を反転した評価値です。
値がなければ空欄にします。stdout には対象局面数 (先手番・後手番別)、hold・replace の局面数と
書き戻した局面数を出します。

両入力と変更後の表を `master validate` と同じ規則で検査します。検査で失敗した場合は `--apply` の有無によらず一覧も master も書き込みません。
`--apply` を省くと一覧だけを書き、master は変更しません。保存には一時ファイルからの原子的な
置換を使い、master が読み込み時から変わっていれば保存を拒否します。既存行の順序は保持し、
復元した行は末尾に追加します。改行は LF になります。master を書き換える他のコマンドと同時に
実行しないでください。一覧は master より先に保存するため、master の保存に失敗しても一覧が残る場合があります。
既存の master の編集経路と同様、表と索引をメモリに保持します。

## `master add-reads`: 読みから追加候補を作る

**`master add-reads` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データの表 |
| `--schema PATH` | — | 語彙と読み条件の表を置いたディレクトリ |
| `--out PATH` | 必須 | 追加候補の表の出力先 |
| `--since VALUE` | 必須 | 追加候補の版のタグ |
| `--min-nodes VALUE` | `900000000` | 取り込む読みのノード数の下限（0 以上） |
| `--draw-pin CP` | `3` | draw 未指定の読みを除く先頭評価値の絶対値の上限（0 以上） |
| `--alt-gap CP` | `40` | 1 位との差がこの値未満なら alt にする（0 以上） |
| `LOGS...` | 必須 | JSONL ファイル、または再帰的に探すディレクトリ（複数指定可） |

```bash
book_mine master add-reads --master moves.tsv --out out/add.tsv --since candidate \
  --min-nodes 900000000 --draw-pin 3 --alt-gap 40 reads.jsonl more-reads
```

`--master`、`--out`、`--since` と 1 つ以上のログパスが必須です。
`--since` は空白だけの文字列やタブ・CR・LF を含む文字列を拒否します。
ノード数の下限は既定 9 億、draw-pin は既定 3 で、どちらも非負整数です。
ログの読み方・除外規則は [共通の読みのログ形式](#読みのログ形式-export--add-reads-共通) に従います。
元データを検査してから読みを比較し、候補を追加した全体にも同じ検査を行います。
同じログファイルを 2 回指定しても、パスを正規化して 1 回だけ読みます。
全局面の読みを一度に比較するため、メモリ使用量は取り込む読みの件数と各 MultiPV のサイズ、
追加候補の行数、報告の行数に比例します。

局面ごとに深い読みだけを残し、各回の先頭値からの差を全回で平均します。手が出なかった回には、その回の末尾の手の差を使います。
平均差が最も小さい手を main にします。平均差の最小値を基準に、`--alt-gap` (既定 40、0 以上) 未満の手を alt、それ以上の手を bench にします。
同じ平均差では、読みの出現回数が多い手、元データの main、1 位の回数が多い手、USI の順で決めます。
評価値のない手、非合法手、成れる角・飛・歩の不成は追加しません。

既存局面には `tree register` と同じ main の保護規則を適用します。保護された main を上回る候補は alt にします。
読みから更新しない既存 main は、元データに値があれば読みの 1 位の手の実測平均 (偶数丸め) と比較します。
既存 main の値が同じか高ければ、その実測平均との差を読みの各候補の点差に加えます。
読みがある既存の main・alt は、schema で置き換え可能な出所 (schema 省略時は `read`・`ext`) なら更新候補になります。
既存の bench・record は保持します。出力は追加・更新する行の差分です。適用するには
`book_mine master add --master moves.tsv --add out/add.tsv --replace --apply` を使います。

既存行は `evals` の値、`nodes`、`value_kind`、`role`、`tier` のいずれかが変わるとき、または `note` の末尾が指定した読みの記録 (読みの回数・1 位からの差の平均) と違うときだけ差分に含めます。
差分を適用した後に同じログと `--since` で実行すると、追加・更新の差分は空になります。
読みを追加・更新する行には `source=read`、空の `lineage`、指定した `since` を書きます。
読みがない既存 main を alt に替える場合は、読みの値と出所を保持します。
既存行の `evals` の値、`nodes`、`value_kind` がすべて同じ場合は、空欄でない `cond` を保持します。それ以外は `cond=unknown` とします。
既存行の `note` には読みの記録を追記します。末尾が同じ記録なら追記を省きます。
各手の evals が 1 個なら `value_kind=single`、N 個なら `mean:N` です (その手が現れた読みの回数)。`--schema` で入力と追加候補の語彙も検査します。

候補の ply は浅い読みも含めた最小値です。evals には手が出た深い読みの実測値を読みの順に保存し、nodes には深い読みの最大値を書きます。
追加する行の cp は整数値が必須です。小数・指数表記でも整数値なら十進整数で evals に保存します。
整数にならない cp や、evals の合計・平均の範囲外は局面と手を示すエラーとし、
候補・報告のどちらも書かずに非ゼロで終了します。
報告用の各回の差は有理数で計算し、差の平均を f64 に変換して有効 12 桁で表示します。
nodes は有効 2 桁の指数表記、note の億ノード数は有効 2 桁に丸めてから表示します。
読みを追加・更新する行の note には読みの回数・1 位の回数・差の平均を書きます。

出力は `--out` の 13 列 TSV と、その名前に `.report.tsv` を付けた報告です。
報告の列は key・reads・shallow_dropped・move・role・mean_gap・firsts・status・reason・
existing_moves・compared_reads・multipv_lengths・compare_n・gaps・reread です。
status は add / update / existing / illegal / not_selected です。`reason` は読みが 1 回なら `single`、
全回で先頭 n 手 (n は最小の MultiPV 本数) に入り、先頭値との差が平均 20 未満かつ各回 40 未満の合法手があれば
`consensus`、それ以外は `fallback` です。読みが一致しない場合も同じ平均差で順位を付けます。
gaps の未出現の回は `NA` です。1 回だけの読みで先頭 2 手の差が 10 未満なら reread は `True`、
それ以外は `False` です。報告は key・move 順、候補は add と同じ行順になります。

出力がどちらか 1 つでも既にあれば拒否し、入力と同じファイルにも書けません。
親ディレクトリは必要なら作り、両方を一時ファイルに書き終えてから確定します。
stdout には読みの取込・除外数、浅い読みの除外数、対象局面数・追加行数・更新行数・非合法手数、
先後別の手数帯 (1–20、21–40、41–60、61 以上) ごとの追加・更新局面数と行数を出します。

## `master one-way`: 台帳から一本道の区間を探す

**`master one-way` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データの `moves.tsv` |
| `--schema PATH` | — | 任意。既存の master コマンドと同じ語彙・読み条件のディレクトリ |
| `--journal PATH` | 必須 | 繰り返し可。tree 台帳の JSON Lines ファイル |
| `--side b\|w\|both` | `both` | 区間を探す側。既定 `both` |
| `--gap CP` | `100` | 1 位 − 2 位の下限（手番側の cp、0 以上）。既定 100 |
| `--min-run N` | `3` | 区間内の対象側の局面数の下限（正数）。既定 3 |
| `--moves VALUE` | — | 初期局面からの USI 手順を引用符で囲む。繰り返すと別の線として出力（繰り返し可） |
| `--max-rows N` | `100000` | 出力行数の上限（見出しを除く正数）。既定 100000。超過時は stderr に打ち切りを表示 |
| `--max-visits N` | `10000000` | 区間探索で辿る手数の上限（正数）。既定 10000000。対象側から次の対象側への辺を 2 手と数え、超過時は stderr に表示して、それまでの表を出力。`--moves` には適用しない |
| `--table PATH` | 必須 | 出力 TSV。既存の出力は置換するが、入力と同じファイルは拒否 |

追加の探索をせず、`tree serve` の台帳にある MultiPV の 1 位と 2 位の差から、
片側が線を外しにくい区間を一覧にします。

```bash
book_mine master one-way --master moves.tsv --journal journal.jsonl \
  --side w --gap 100 --min-run 3 --table one-way.tsv
book_mine master one-way --master moves.tsv --journal journal.jsonl \
  --moves "7g7f 3c3d 2g2f" --table line.tsv
```

同じ（条件の指紋、局面）の有効な行は最初の行を保持します。その後、MultiPV が 2 本以上ある
読みだけを候補にし、既存の比較順で探索上限ノード数、本数の多い読み、指紋の辞書順が小さい読みを優先します。
候補がなければ「不明」です。深い 1 本の読みが浅い 2〜3 本の読みを隠すことはありません。
台帳パスは絶対パスへ正規化してソート・重複排除し、その順、ファイル内の行順で読みます。
不正な読みと、最初の行と値が異なる重複行は除外し、実行の最後に指紋ごとの件数を stderr に 1 行ずつ出します。
追記途中の改行のない末尾も除外します。台帳を書き込み中は共有ロックの取得に失敗します。
台帳は逐次読みし、必要な局面の行を一時ファイルに退避して、既存のディスク分割方式で重複を検査します。
選択した読みは局面ごとに 1 件だけ保持します。指紋の計算は条件ごとにキャッシュします。
メモリは主に元データの局面・手と読み条件数に依存し、一時ディスク量は対象局面の台帳行数に比例します。

選んだ読みの MultiPV の先頭 2 本を順位として使い、その差が `--gap` 以上なら一本道の局面です。
読みが無い、MultiPV が 1 本以下、宣言勝ちの場合は不明です。
詰みは台帳に保存された符号付きの `±(30000 − 詰み手数)` をそのまま用います。

区間は対象側の一本道の局面から、読みの 1 位が元データの `main` / `alt` にある場合だけ進み、
相手側は `main` / `alt` のすべての応手を辿って次の対象側の一本道の局面へつなぎます。
`bench` / `record` は両側とも辿りません。相手側の読みは必要ありません。
この連なりに前の局面がない所から、延長できなくなるまでの区間を出し、途中からの接尾区間は重複して出しません。
枝分かれは手順ごとに別行です。一方の応手で途切れ、他方で続く場合は短い区間も出します。
途切れ方だけが違い区間内の手順が同じなら 1 行です。循環は同じ局面を再訪する直前で止めます。
始点のない循環成分は、まだ辿っていない局面の key 辞書順で始点を選びます。
出力順は始点 key、各応手の USI 辞書順です。
循環のない部分では残りの最長長を局面ごとに求め、`--min-run` に届かない枝を刈ります。
循環へ到達できる部分では長さによる枝刈りをせず、`--max-visits` で探索量を制限します。

区間表の列:

| 列 | 意味 |
|---|---|
| `side` | 対象側 `b` / `w` |
| `start_ply`, `end_ply` | 始点の元データの最小 ply（初期局面は 1）と、区間の手数を加えた終点の ply |
| `run` | 対象側の一本道の局面数。相手側は数えない |
| `start_key`, `end_key` | 始点・終点の ply を除いた SFEN |
| `start_value_black`, `end_value_black` | 各端点の 1 位の値を評価値に換算したもの |
| `min_gap` | 区間内の対象側の局面の最小の差（手番側視点） |
| `moves` | 始点から終点の局面までの USI 手順。終点で指す手は含まない。`2 * (run - 1)` 手 |

`--moves` 時は `--side` / `--min-run` による絞り込みをせず、指定した各手の直前の局面を 1 行ずつ出します。
元データに未登録の局面も対象です。終端の、指す手が指定されていない局面は出しません。
列は `line`（指定手順の番号、1 始まり）、`ply`（初期局面は 1）、`side`、`key`、
`best_move`、`best_value_black`、`second_move`、`second_value_black`、`gap`、`one_way`、
`played_move`、`played_best` です。値は評価値、`gap` は手番側視点です。
`one_way` と `played_best` は `yes` / `no` / `unknown`、欠けた手と値は空欄です。
`played_best` は指定手が読みの 1 位かどうかを示します。

これは探索条件の異なる読みも使う診断用の表です。2 位以下の値は枝を伸ばしていない 直接の読みなので、
準備の線のように途中を互角と読む線では差が小さく出ることがあります。
一本道と判定されないことは、代替手が安全な証拠ではありません。伝播後の値や実戦の勝ちやすさも表しません。

## `master export`: 定跡・プリセット・注釈の書き出し

**`master export` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 13 列の元データ |
| `--out PATH` | 必須 | 下記 4 ファイルの接頭辞 |
| `--tier wide\|curated` | `wide` | wide は全行、curated は curated の行だけ |
| `--schema PATH` | — | 3 表による source・cond・lineage の語彙検査 |
| `--reads PATH` | — | JSONL ファイル、または再帰的に `*.jsonl` を探すディレクトリ。複数指定可 |
| `--journal PATH` | — | 深さを照合する tree 台帳の JSONL ファイル、または再帰的に `*.jsonl` を探すディレクトリ。tree 台帳でないファイルは飛ばす。複数指定可 |
| `--journal-limit FILE=BYTES` | — | 台帳ファイルごとの読み取り長。繰り返し可。下記参照 |
| `--journal-cache DIR` | — | 台帳の検証済みの先頭部分を再利用するキャッシュ。下記参照 |
| `--min-nodes VALUE` | `900000000` | 取り込む reads のノード数の下限 (非負整数)（0 以上） |
| `--draw-pin CP` | `3` | draw の指定が空の読みで、先頭の評価値の絶対値がこの値以下なら除く (非負整数)（0 以上） |
| `--bad-eval CP` | `-150.0` | 到達局面の値がこの値以下なら報告 (有限値) |
| `--strict-bad-eval` | off | 悪い到達局面が 1 つでもあれば、非ゼロで終了し書き出さない |
| `--base .db` | — | 比較元の定跡。局面の追加・削除と、手の集合が変わった局面の数を表示 |
| `--threads N` | `0` | 元データの局面検査・台帳の解析と検証・応手グラフ構築・到達局面の検査のスレッド数 (0 = 全コア)。出力はスレッド数によらない |
| `--force` | off | 既存の出力を置き換える |

```sh
book_mine master export --master moves.tsv --out out/book --tier wide
book_mine master export --master moves.tsv --out out/book --schema schema \
  --reads reads.jsonl more-reads --min-nodes 900000000 \
  --journal state/journal.jsonl more-journals --force
```

出力先の親ディレクトリは、書き出すときに必要なら作成します。元データ全体に `master validate` と同じ検査を行い、
誤りがあれば全件報告して書き出しません。検査後に tier で絞り、局面の key、role (main、alt、bench、record)、
USI の手の順に並べます。入力は変更しません。段別の所要時間を標準エラーへ出します。

bench は record と同じく `.db` に value=-30000/count=0 で残し、どのプリセットでも選びません。

schema の表と検査は [元データの schema](#元データの-schema) を参照してください。
`"sources"` には `sources.tsv` の source → description を行順で書きます。省略時は空のオブジェクトです。
`"conditions"` は `conditions.tsv` の name を鍵とし、各行の name 以外の列を文字列で写します。
`fingerprint`、`eval`、`stop`、`threads`、`hash_mb`、`multipv`、`machine`、`note` のほか、
`engine_sha256`、`nodes_counting`、`draw_black`、`draw_white` も含みます。空欄は空文字列です。
`--schema` 省略時は `sources` と同じく空のオブジェクトです。手の `cond` から条件の説明を引けます。

出力は次の 4 ファイルです。いずれかが既存なら `--force` が必要です。ディレクトリへの出力や、
元データ・読みのファイル・台帳・base・schema の各表と同じファイルへの出力は `--force` でも拒否します。
全ファイルを出力先と同じディレクトリの一時ファイルに書き終え、既存の出力をそれぞれ
同じディレクトリの一時名へ rename で退避してから、新しいファイルを順に確定します。
途中で失敗したら、確定済みの新しい出力を削除し、退避した出力を元の名前に戻します。
復元にも失敗した場合はエラーに退避先のパスを含めます。全て成功したら退避先を削除します。新しい出力を全て確定した後に退避先の削除だけが失敗した場合は、新しい出力を残したまま、退避先のパスを含むエラーで終わります。
失敗時は残った一時ファイルを削除し、新しく作った親ディレクトリも空の場合だけ削除します。
4 ファイル全体は単一の原子的操作ではありません。`--force` では退避から確定までの間、元の名前に出力が無い (退避先の一時名にだけある) 時間があり、クラッシュや電源断ではその状態や一部の出力が残り得ます。

| ファイル | 内容 |
|---|---|
| `<prefix>.db` | `#YANEURAOU-DB2016 1.00`。局面は `sfen <key> 0`、手は `<move> none <value> 0 <count>`。main は value=100/count=2、alt は 100/1、bench・record は -30000/0 |
| `<prefix>.default.explore.txt` | main・alt が合計 2 手以上ある局面で main のみを選ぶプリセット |
| `<prefix>.random.explore.txt` | 同じ局面で main・alt の全手を選ぶプリセット |
| `<prefix>.annot.json` | UTF-8、2 空白インデント、末尾改行付きの注釈 |

各プリセットの冒頭には名前と DB のファイル名・SHA-256 が入ります。
注釈の最上位の鍵は `format` (`rshogi-book-annotations`)、`version` (2)、
`book` (`file` と `sha256`)、`sources`、`conditions`、`positions` の順です。
条件の説明と深さは欄の追加であり既存の意味を変えないため、version は 2 のままです。`master check` は version 1 と 2 の両方を受け付け、それ以外と version の欠落を拒否します。
`positions` の鍵は手数を除いた SFEN で、各局面には次の値があります。

- `ply`: 元データの同じ局面にある空でない ply の最小値。全て空なら null。
- `moves`: USI の手を鍵とするオブジェクト。各手は `role`、`source`、`nodes`、`cond`、`value_kind`、`note`、
  `since`、`tier` の文字列、カンマで分けた `lineage` の配列、数値の配列 `evals`、
  相手の返信の配列 `replies`、整数 `depth_after` を持ちます。
  `--journal` を指定し、`cond` から指紋を特定できた手には、探索深さの整数配列 `depths` も追加します。
- `read`: 採用した読みがある場合だけ追加する集計。
  `n` は読みの回数、`nodes` は最大ノード数を有効数字 2 桁の指数表記にした文字列
  (例 `1.2e9`)、`top` は各読みの先頭の評価値の平均、`main` は元データの main が
  読みに含まれた回の評価値の平均 (無ければ null)、`main_n` はその回数です。
  平均は有理数で計算した後に浮動小数へ変換し、小数点以下 1 桁に偶数丸めします。
  `12.0` のように整数値でも浮動小数として書きます。

`depths` は同じ指紋・局面で採用した読みの MultiPV にその手があれば、その `depth` を 1 要素の配列で出します。
同じ指紋・局面では、有効な engine の行があればその最初の行を、無ければ有効な取り込み行の最初の行を使います。
対象の読みが無い手や、採用した読みの MultiPV に含まれない手は `[]` です。
`--journal` 省略時や `cond=unknown` など指紋を特定できない手では欄を省略します。
欄なしは未照合、空配列は照合したが該当する読みなしを表します。
schema 指定時は条件名から指紋を解決し、指紋が空欄の条件には `depths` を書きません。
schema 未指定時だけ台帳の指紋の先頭 8 桁から解決し、先頭が衝突する場合はエラーにします。

台帳は `tree serve` の形式を使います (`kind` は形式の版)。
`provenance=engine` の行と、`provenance` が `journal:` で始まる行を照合します。
`tree import-journal` や `tree serve` で取り込んだ読みは、合流した台帳を `--journal` に渡せば照合できます。
`tree serve --imported-journal <PATH>` で取り込んだ行は別ファイルに入るため、そのファイルも export の `--journal` に渡してください。

合流した台帳だけを渡すと、各台の台帳を渡したときと `depths` が異なる場合があります。
`tree import-journal --on-conflict keep-existing` では、複数の台帳で同じ指紋・局面の読みの値が違うと、
先に取り込んだ読みが残り、後から来た読みは `--conflicts-out` の一覧に出ます。
各台の台帳を直接渡すと、正規化したパスの辞書順で最初の有効な engine の行が選ばれます。
取り込み時は元の `provenance` にかかわらず `journal:…` に書き換わるため、
各台の台帳にある engine 以外の由来の行も、合流した台帳では `depths` の根拠になり得ます。
各台の台帳を合流した台帳で置き換えて削除する前に、両方の入力で export し、注釈が一致することを確かめてください。

最初の確定行が JSON でない、`kind` が無い、または `kind` が `book-tree-` で始まらないファイルと、
確定行の無いファイル (空ファイルを含む) は丸ごと飛ばし、
`journal: skipped (not a tree journal): <path>` を stderr に出します。
tree 台帳と判定したファイルでは、不正な確定行や異なる形式の版はエラーにします。
照合する行は出力対象外の局面も読みの妥当性と指紋・条件の一致を検査し、不正な行は数えて飛ばします。
末尾の改行の無い未完了行だけを無視します。入力の変更やロック取得はしません。
`--journal-limit FILE=BYTES` を繰り返すと、指定ファイルは先頭から BYTES バイトまでしか読みません。
例えば `--journal state/a.jsonl state/b.jsonl --journal-limit state/a.jsonl=12345 --journal-limit state/b.jsonl=67890` です。
0 バイトは空として扱い、正の長さは改行 (`LF`) の直後であることが必要です。ファイル長を超える指定、
改行境界以外、同一ファイルへの重複指定、`--journal` の展開結果にないファイルの指定はエラーです。
パスは正規化して照合し、`=` を含むファイル名は最後の `=` で長さを区切ります。
ディレクトリ自体に長さは指定できませんが、その中の個別ファイルには指定できます。
同じファイルが --reads にも含まれる場合 (ディレクトリ指定を含む)、読みの集計にも同じ長さを適用します。
制限のないファイルは開いた時点のサイズまで読みます。ディレクトリ指定は新しいファイルも探索するため、
再現可能な入力に固定するには、ファイル一覧を `--journal` に明示し、全ファイルに長さを指定してください。
指定範囲の内容が変わらなければ、その後の追記は出力に影響しません。

`--journal-cache DIR` を指定すると、完全な行までの検証結果を台帳ごとに保存します。
保存するのは行数の集計、浅くなく結果のある検証済みの読み、先頭行で判定した台帳の種類です。
次回は、形式の版・実行ファイルの SHA-256・正規化した台帳のパスが一致し、読み込む範囲に
保存済みの先頭部分がすべて含まれ、その SHA-256 も一致する場合に再利用します。
保存した読みと追記部分の読みをファイル順・行順に処理し、指定した元データに合わせて採用する読みを選びます。
すべての台帳に `--journal-limit` を指定したときは、先頭部分とキャッシュの照合を台帳とキャッシュそれぞれ最大 32 本まで同時に開いて並列化します。
キャッシュが無いか破損している場合、または照合が合わない場合は、その台帳を最初から解析します。
export が成功した後、再利用できなかった台帳と、完全な行までの長さが伸びた台帳のキャッシュを更新します。
書きかけのキャッシュはシステムの一時ディレクトリに作り、export が成功した後で DIR へ写します。最初の実行では、一時ディレクトリと DIR のそれぞれに、全台帳の読みの分の空き (台帳 12 GB に対して 2〜3 GB) が要ります。読み直す間にキャッシュが書き換えられたら、export はエラーで止まります。
指定を省略すると、各台帳を毎回最初から解析します。
キャッシュ使用時は標準エラーに再利用・再解析・保存・保存失敗の台帳数と `journal-cache-publish` の所要時間を出します。
キャッシュを開けない場合や保存できない場合は警告を出し、書き出し自体は成功扱いにします。保存失敗の原因は最初の 1 件を表示します。

各ファイルを開いた時点のサイズ (長さ指定時はその範囲) まで行ごとに読み、出力対象の局面の読みだけを保持します。
正規化したパス順に台帳を処理し、未解析の行をファイル内で最大 2 MiB・1024 行ずつまとめて JSON の解析・指紋の再計算・局面の正規化・読みの検証を並列に進めます。
次の行を読みながら 2 MiB の上限を確認し、超えた時点で読み込み済みの行を処理します。2 MiB を超える行は単独で処理します。
解析エラーと読み込みエラーは、入力順で先に発生したものを報告します。
同じ由来の行の優先順は正規化したパス順・ファイル内の行順で決めます。
重複判定は台帳と同じく MultiPV 全体の move/cp/depth と bestmove を使い、
同じ指紋・手数を除いて正規化した局面の重複はファイルをまたいでも 1 回に数えます。
nodes・計測時間・手数だけが違う読みも重複です。同じ指紋・局面で値や深さが異なる行は衝突として数え、上記の優先順で 1 行を採用します。
engine の行数 (`engine`)、取り込み行数 (`imported`)、照合対象外の行数 (`other`)、採用数、重複数、不正行数 (`invalid`)、値の衝突数 (`conflicting`)、未完了の末尾を無視したファイル数、
飛ばしたファイル数 (`skipped-files`)、エラー数 (不正な確定行では最初のエラーで終了) を stderr に出します。
`--reads` のノード数・draw の絞り込みは `--journal` には適用しません。
`.db` の値・深さ・採択数には探索深さを使いません。

`replies` は、その手を指した後の相手の全合法手のうち、選択した tier の定跡局面に着く手を
USI 順に並べたものです。`depth_after` は main・alt の辺だけから作る 2 手単位のグラフで、
強連結成分を縮約して求めます。成分内の局面数を n とすると重みは `2 × (n − 1)`、
成分間の辺の重みは 2 とし、最長路を求めます。同じ局面への返信だけなら 0、
同じ成分の別局面ならその成分の最長路、別成分なら 2 と相手成分の最長路の和を候補にし、
手ごとの最大値を使います。bench・record は常に 0 です。実際に指せる手数や評価値を保証する値ではありません。

到達検査は初期局面から先手・後手を別々に辿り、自分は main・alt、
相手は全合法手のうち定跡の局面へ着く手を使います。自分の手番の値は
`read.main`、main の evals の平均、`read.top` の順に選びます。
stdout には curated main と wide alt が混在する局面の警告、悪い到達局面と経路、
値が無い局面数、base との差、tier・role・source・since の件数、
プリセット局面数・返信リンク数・最大 depth_after、DB の SHA-256 をこの順に出します。

### 読みのログ形式 (export / add-reads 共通)

UTF-8 の JSON Lines (1 行 1 オブジェクト) を使います。先頭の BOM と空行は許容します。
ファイルを複数指定でき、ディレクトリは再帰的に `*.jsonl` を探します。

```json
{"key":"lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b -","ply":1,"nodes":900000000,"multipv":[{"move":"7g7f","cp":25}],"draw":{"b":0,"w":0}}
```

`key` は手数を除いた SFEN、`ply` は局面の手数、`nodes` は探索ノード数です。
`multipv[].move` は USI の手、`multipv[].cp` は**手番の側から見たセンチポーン**です。
`draw` は読みで指定した引き分け設定のオブジェクトです。値そのものは比較に使わず、
空でないオブジェクトかどうかで draw 未指定を判定します。

reads はパスを正規化して重複を除き、パス順・行順で取り込みます。
`master export` では、`--tier` で絞った後の定跡にある局面の読みは、MultiPV と数値を丸ごとメモリに保持します。
それ以外の局面の行は key の正規化直後に除外し、合法手の検査や読みの保持をしません。
メモリは対象局面の読みの総サイズに比例し、対象外の読みは注釈に含めません。
`master add-reads` は全局面が対象で、読みと件数を集計します。
取り込む行については、以下を検査します。
key は両玉を持つ SFEN の 3 フィールドを正規化し、ply は 1 以上の整数、
multipv は重複のない文字列 move と有限な数値 cp の配列であることを検査します。
nodes・cp は整数または小数です。整数はそのまま、小数の字面は f64 に読み、
その最短の十進表現を正確な有理数にして比較・合計します。
JSON の規格の外の値 (NaN・Infinity) を含む行は、使わない欄にある場合も malformed に数えます。
不正な行、ノード数不足、評価値が降順でない読み、先頭が非合法手の読み、
draw が未指定・null・空オブジェクトで先頭値が draw-pin の範囲内の読みを除きます。
draw は null またはオブジェクトだけを受け付けます。
key・nodes・ply・順序付きの (move, cp) が一致する読みは 1 回にまとめます。
局面ごとの最大ノード数を N とし、`nodes × 3 > N` の読みだけを集計に使います。

## `master close-alternatives`: 木の main に値が近い候補手を探す

**`master close-alternatives` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データの `moves.tsv` |
| `--schema PATH` | — | 元データの語彙・読み条件のディレクトリ |
| `--gap CP` | `30` | 手番側の main と候補手の差の上限。0 以上 |
| `--min-ply N` | `1` | 局面の SFEN 手数の下限。手数が不明な局面も含めるには `0` |
| `--side b\|w\|both` | `both` | 対象局面の手番 |
| `--ramu b\|w\|both` | `both` | RAMU として辿る側 |
| `--mover ramu\|opponent\|both` | `both` | RAMU 側を選ぶ前に、各側から見た対象局面の手番を絞り込む |
| `--opp-freq PATH` | — | 相手の手の頻度。手数を除いた SFEN キー順のテキスト `.db` |
| `--weight-floor X` | `0.0001` | 頻度 DB があるときに辿りを止め、これ未満の局面を一覧から外す下限。有限の 0 以上 |
| `--max-visits N` | `10000000` | 先手・後手の継承で調べる辺の合計上限。先手から処理する。超える場合は標準エラーに通知し、そこまでの結果を出す |
| `--table PATH` | 必須 | 候補手の一覧 TSV |
| `--enqueue-out PATH` | — | `tree enqueue --from` 用の JSON Lines |
| `--id-prefix VALUE` | `ca` | キュー ID の接頭辞。英数字・`_`・`-` の 1〜40 文字 |
| `--depth N` | `3` | キューに出力する木の段数（0〜20） |
| `--priority N` | `50` | キューの優先度（0〜1000000） |
| `--opp-n N` | `3` | キューに出力する木で相手の手番に伸ばす上位の手の数（1〜8） |
| `--max-rows N` | `200` | キューに書く局面数の上限。TSV の行数は制限しない |

木の延長で main の先だけを読んだ局面などから、浅い木で枝を広げて読み直す候補を探します。
元データ全体から、main の `value_kind` が `tree:K` で、`single` または `unknown` の
alt・bench が指定の差以内にある局面を選びます。record は対象外です。
main が成る手で、候補が同じ移動元・移動先の角・飛・歩の不成なら、その候補を除きます。
銀・桂・香の不成は候補に残します。
差は手番側の値で main − 候補手とし、上限と同じ差や、候補手の値が main を上回る場合も含めます。
値は元データの `evals` の平均を偶数丸めした整数です。

```sh
book_mine master close-alternatives --master moves.tsv --gap 30 \
  --opp-freq frequency.db --table close-alternatives.tsv --enqueue-out queue.jsonl
```

頻度 DB があるときは `master walk` と同じく、初期局面から RAMU の側ごとに辿ります。
RAMU は main を指し、相手は頻度に従います。局面・手ともに局数下限は 3、初期局面から 80 手で停止します。
同じ手数で合流する経路の重みは合計し、元データの main の手数で到達した重みを使います。
その手数に到達しなければ最初に到達した手数の重みを使います。
walk で子を一つも辿らなかった局面では、RAMU の手番なら main、相手の手番なら main と alt の各子に親と同じ重みを継承します。
相手の手番で応手を辿った局面では、辿った応手の頻度割合の合計を `used` とし、
辿らなかった main と alt の各子に、walk の `rare` 行と同じ `親の重み × (1 − used)` を継承します。
頻度 DB で辿った応手が 100% を占め、残りの重みが 0 のときは継承元を登録しません。
継承した先でも、RAMU の手番なら main、相手の手番なら main と alt に同じ重みを引き継ぎます。
複数の継承元から合流したときは最大の重みを使います。walk で到達した局面には walk の重みを表示します。
頻度 DB を指定した場合は重みが付かない局面を除きます。

局面ごとに `--mover` に合う RAMU 側を残します。両側に重みがある局面は大きい側を採用し、同じ重みなら先手を採用します。
頻度 DB を省くと `weight`・`weight_source`・`anchor_ply`・`moves` は空欄になり、
`--ramu` と `--mover` に合う側を採用します。両側が条件に合えば先手を採用します。

TSV は局面と候補手の組ごとに 1 行です。重みの降順、次に手数・key・候補の USI 手の昇順に並べます。
列は `key ply side weight weight_source anchor_ply main_move main_value_black main_value_kind alt_move alt_value_black alt_value_kind gap moves ramu mover` です。
`ramu` は採用した側 (`b` または `w`)、`mover` は対象局面を指す側 (`ramu` または `opponent`) です。
`ply` は main の SFEN 手数で、元データが空欄なら到達した手数を使い、経路もなければ空欄です。
`weight_source` は walk の重みなら `walk`、継承した重みなら `inherited` です。
`anchor_ply` はその重みを得た walk 局面の SFEN 手数です。
`moves` は採用した到達重みに対応する初期局面からの代表 USI 手順です。継承時は継承元からの手順も含みます。
`_black` の列は評価値、`gap` は手番側の視点です。

キューには表と同じ順で 1 局面につき 1 行を書きます。根は `sfen <key> <ply>`、
ID は `<接頭辞>_<ply>_<key の SHA-256 先頭 16 桁>_<own>` です。キューに書く局面には正の SFEN 手数が必要です。
`own` には `ramu` の側を指定します。どちらの手番でも、根で合法な候補を差の昇順、同じ差なら USI の昇順で最大 8 手 `opts.extra` に入れます。
相手の手番では `opp_n` の上位手に加えて `opts.extra` の手を伸ばします。RAMU の手番では `opts.extra` のうち MultiPV に入った手を伸ばします。
メモには採用した `ramu`・`mover` と、到達重みの情報を含めます。
出力先に入力と同じファイルや、TSV と JSON Lines に同じファイルは指定できません。

## `master main-changes`: 元データの main の変更

**`master main-changes` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--before PATH` | 必須 | 比較元 / 比較先の元データ |
| `--master PATH` | 必須 | 比較元 / 比較先の元データ |
| `--out PATH` | 必須 | 変更一覧 TSV |
| `--opp-freq PATH` | — | 相手の手の頻度。手数を除いた SFEN のキー順に並んだテキスト `.db` |
| `--walk PATH` | — | `master walk --table` の出力。指定時はこの表から重みと最初に通った経路を取得し、頻度 DB からの辿りを省く |
| `--cycles PATH` | — | `master cycles --apply` と同時に出した表 |
| `--audit PATH` | — | `master audit --apply` と同時に出した表 |
| `--hold-early PATH` | — | `master hold-early --apply` と同時に出した表 |
| `--max-ply N` | `80` | 頻度による辿りの手数上限。補完探索は固定で 20 手以内 |
| `--min-games N` | `3` | 頻度で辿る局面と手の局数下限。継続率の集計には適用しない |
| `--weight-floor X` | `1e-5` | 頻度で辿る重みの下限 (正の有限値) |
| `--max-positions N` | `100000` | 変更局面数、補完探索の訪問局面数、頻度による辿りの各側の進行回数の上限（1 以上）。補完探索は上限で新規局面の追加を止め、未発見の経路を unreached として出力する。他の超過はエラー |

```sh
book_mine master main-changes --before before.tsv --master moves.tsv \
  --out main_changes.tsv --opp-freq frequency.db \
  --cycles cycles.apply.tsv --audit audit.tsv --hold-early held.tsv
```

両方の元データに main があり、USI の手が異なる局面を報告します。追加・削除された局面と、
手が同じで値だけ変わった局面は対象外です。入力は変更せず、出力 TSV は既存なら置換します。
元データは 13 列の形式を使い、事前に `master validate` を通してください。
出力を入力と同じファイルにする指定は拒否します。

重みの降順、比較先の ply の昇順 (空欄は 0)、key 順に並べます。
TSV の列は次のとおりです。

- `key`, `ply`, `side`: SFEN の 3 フィールド、比較先の手数、先手 / 後手。
- `old_main`, `new_main`, `old`, `new`: 旧手・新手の USI と日本語棋譜表記。
- `old_evals`, `new_evals`, `old_value_black`, `new_value_black`: 元の評価値列と、偶数丸めした平均を評価値で表した整数。値なしは空欄。
- `old_value_kind`, `new_value_kind`, `old_source`, `new_source`, `new_since`: それぞれの値の出所・手の出所と、新しい手の since。
- `origin`: 下記の分類。
- `weight`: 止まりの各行について、`moves` 中でその局面から手を指す場合に行の重みを加算。同じ行で循環して再訪した局面は 1 回だけ数える。終端の局面自体は加算しない。
- `path_status`, `moves`, `path`: 重みを加算した最初の辿りで保存した経路の有無 (`found` / `unreached`)、USI と棋譜表記。経路がない変更先の ply < 20 の局面だけ、比較元の ply < 20 の main・alt を幅優先で 20 手以内まで探索して補う。同じ長さなら元データの手の順で選ぶ。初期局面は `found` で経路は空欄。上限までに到達しない場合も `unreached`。
- `covered_games`, `reply_games`, `continuation_rate`, `top_replies`: 新 main を指した後の相手の応手の局数、継続する局数の比率、局数上位 3 手の棋譜表記と継続 / 出口。

`--walk` がなければ、`--opp-freq` と比較先の main を使い、`master walk` と同じ辿りを先手・後手で行います。
両方を省略すると重みは 0 です。先手・後手の辿りを合算するので、重みは局面への到達確率そのものではありません。
頻度 DB は必要な局面だけをファイルから引き、元データはディスクに索引化します。
変更行と到達経路は指定した上限内だけメモリに保持します。上限を増やすと必要メモリも増えます。

継続率は、新 main の次の相手の各応手について、その手を指した先に比較先の main がある局数を分子、
観測された全応手の局数を分母にします。同一手の複数行の count は合計し、反転キーは検索しません。
頻度 DB なしでは 4 列とも空欄、観測なしでは局数は 0、比率と上位応手は空欄です。
序盤に限らず全変更局面を集計し、上位応手の同数時は USI 順にします。非合法な応手はエラーです。

分類は、最終 main と適用表の手が一致した場合に限り、次の優先順で付けます。

1. `cycle`: cycles の `role=main` の行の `new_main` と一致 (循環を塞ぐ変更)。
2. `hold`: hold-early の `class=hold` の `old_main` と一致 (保留による復元)。`early-replace`: `class=replace` の `new_main` と一致 (継続条件を満たして残した変更)。
3. `audit`: audit の `main` と `best` が異なり、`best` と一致。
4. `registration-propagation`: 上記に該当しない変更。登録・伝播などの残りであり、原因を証明する分類ではありません。

この優先順は書き出し前の適用順 (audit → hold-early → cycles) に合わせ、後段の判定を優先するためです。
適用表だけでは実際に apply したかは確認できません。適用時の表を渡してください。
hold-early の表は指定キーによる保留と継続不足による保留を区別しないため、`hold` から保留理由の詳細は断定しません。
比較元と最終表で同じ手に戻った局面は変更一覧に出ません。

値の比較は「旧手を比較先の表で再評価した値」ではなく、比較元の main の値と比較先の main の値を使います。
棋譜表記は移動先を毎手明記し、移動元・「同」は省きます。

## `master diff`: 2 つの定跡の差分

**`master diff` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `OLD` | 必須 | 比較元の定跡（`.db`） |
| `NEW` | 必須 | 比較先の定跡（`.db`） |

```sh
book_mine master diff old.db new.db
```

手数を除いた SFEN の 3 フィールドをキーに、局面数・追加・削除・手の変更の数と
Markdown の表を stdout に出します。手の集合が同じでも記載順が異なれば変更です。
評価値・深さ・count だけの違いは表示しません。手のない局面は比較から除きます。
表は変更、追加、削除の順で、各区分は局面キー順です。変更・追加の手数は new、
削除の手数は old の値です。同じ局面の複数のブロックは手を記載順に連結し、
手数は最後のブロックの値を使います。

## `master check`: 書き出した定跡とプリセットの検査

**`master check` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `DB` | 必須 | 書き出した定跡 (.db) |
| `ANNOTATION` | 必須 | 手の role・evals・read を持つ注釈 (.annot.json) |
| `PRESET` | 必須 | 指す手のプリセット (.explore.txt) |
| `--bad-eval CP` | `-150.0` | 自分の手番の局面で、指定した評価値（有限値）以下を報告する |
| `--threads N` | `0` | グラフ構築のスレッド数 (0 = 全コア) |

```bash
book_mine master check book.db book.annot.json book.default.explore.txt --threads 2
book_mine master check book.db book.annot.json book.random.explore.txt --bad-eval -150
```

入力は順に YaneuraOu 形式の `.db`、手の注釈 `.annot.json`、プリセット `.explore.txt` です。入力は変更せず、結果を標準出力へ出します。`--bad-eval` は有限の数値 (既定 `-150`)、`--threads` はグラフ構築のスレッド数 (既定 `0` = 全コア) です。

- 注釈の `book.sha256` と DB の SHA-256、局面ごとの手の集合の一致を確認します。DB の重複局面・重複手・空の局面はエラーです。
- `preset membership errors` は DB に無い局面・手、`preset record selections` は role が `bench` または `record` の手の選択です。それぞれ該当する局面・手を一覧にします。
- 先手・後手それぞれを自分として初期局面から辿ります。自分はプリセットの手 (指定の無い局面は `main`) と DB の手の共通部分を使い、相手は合法手のうち DB 内の局面へ戻る手を使います。自分の非合法手は辺にせず、側ごとに `illegal own moves b/w` で除外数を出します。先後反転も行いません。プリセット行は `sfen <盤面> <手番> <持ち駒> <手>...` で、同じ局面の行は手の集合を併合します。
- `decided positions` は、自分の手番で DB にある到達局面のうち、値が閾値 (`--bad-eval`、既定 -150) 以下の局面数です。勝ち筋を伸ばした定跡では負けている側の手番の局面も必ず入るので、誤りとしては扱わず件数と内訳を記録します。値は `read.main`、main の `evals` の平均 (閾値判定は丸めなし、表示は有効 6 桁)、`read.top` の優先順で取り、いずれも無ければ `positions without a value` に数えます。循環の内部も検査し、悪い局面ごとに直前の自分の手と根からの手順例を出します。
- 手順数は合流前の異なる手順を別々に数えます。辺が無い局面への到達を `exit ply=N`、循環する強連結成分への最初の到達を `cycle-entry ply=N` として集計します。`N` は到達局面までの初期局面からの手数です。相手が定跡外へ出る手は数えません。
- 循環は 2 局面以上の強連結成分または自己ループです。成分ごとに局面数、内部の辺数、16 手以内の最短循環の手数、`within-16` (16 手以内か)、入口局面と根からの手順例を出します。入口例は別の循環成分を経由する場合もあります。`within-16` は遡る手数の目安で、実際の千日手成立や連続王手の判定ではありません。
- 循環のある側の `total` は出口と循環入口の手順数の合計です。循環内の手順や最初の同一局面再訪までの手順数ではありません。循環の無い側では全出口までの総数・手数分布を数え、`repetitions=0` を出します。カウントは `u128` で、上限を超える加算は `u128::MAX` で止め、その側の `paths` 行の末尾に ` (counts saturated at u128::MAX)` を付けます。止めた側の `total` と手数ごとの数は下限の値です。`repetitions=0` かどうかは循環の有無だけで決まり、手順数の大きさには依りません。

終了コードは membership error があれば **1**、無ければ **0** です。`decided positions`・record の選択・値の無い局面・循環だけでは失敗にしません。入力不正や読み込み失敗も **1** です。

メモリは入力の局面・手とグラフの頂点・辺に比例します。先後は順番に処理し、手順数は手数ごとの二面の配列で伝播するため、手順ごとの訪問済み集合は保持しません。SCC 分解は `O(V + E)`、分布は最大手数を `L` として最悪 `O((V + E) L)` (実際にはその手数で届く頂点・辺だけ) です。最短循環は成分内の辺だけを使い、各頂点から深さ 16 まで幅優先探索します。16 手以内に循環が無ければ `shortest-cycle=>16 within-16=false` とし、それ以上の長さは求めません。探索予算は成分ごとに頂点の取り出しと辺の検査の合計 10,000,000 回です (成分外への辺の検査も含む)。予算内に最短性を確定できなくても、16 手以内の循環が見つかっていれば、そのうち最も短い手数を `N` として `shortest-cycle=<=N within-16=true` とします。循環が 1 つも見つかっていない場合だけ `shortest-cycle=unknown within-16=unknown` とします。探索用の距離は頂点ごとに 1 バイトで、作業メモリは `O(V)` です。

出力は各見出しの後に明細を置き、所属エラー、record 選択、bad-eval (先手・後手の順)、値の無い局面数、`paths b`、`paths w` の順です。循環成分の一覧と非合法手の数は各側の paths 節に含めます。bad-eval と paths の明細は一時ファイルに蓄えてから出力し、両側のグラフを同時に保持しません。

## `master audit`: 定跡の元データの点検

**`master audit` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データの表 |
| `--apply` | off | 条件を満たす局面の main を置換し、元データを原子的に保存する（--since が必要） |
| `--replace-curated` | off | curated の行がある局面でも main の置換・alt の降格を行う |
| `--demote-alts` | off | main の置換・控えの復帰・合流手の追加・main の選び直しの後、悪い alt を bench (控え) にする。`--apply` なしでは件数だけ確認する |
| `--revive-bench` | off | 値が戻った bench を alt に戻す。main・alt の無い局面では、値のある bench を伝播の前に main・alt に戻す (下の説明)。`--apply` なしでは件数だけ確認する。`--fill-replies` とは併用不可（--fill-replies と併用不可） |
| `--bad-eval CP` | `-150` | alt の降格に使う値の上限 (手番側からの整数値) |
| `--since VALUE` | — | 置換の note に付けるタグ。空白だけ・タブ・改行は不可（`--apply` 時は必須） |
| `--schema PATH` | — | 語彙と読み条件の表。sources.tsv の replaceable=1 の source だけ置換できる。省略時は read・ext |
| `--table PATH` | 必須 | 点検の表 (TSV) の出力先 |
| `--line CP` | `40` | 点検の線。main が 1 位からこの値以上負ける局面を表に出す。`--deep-plies` を指定したときは線未満の局面も対象にする。`--switch-rule propagated` では要約の区切りと `--bridge-table` の線だけに使う（1 以上） |
| `--switch-rule line\|propagated` | `line` | main を替える局面の決め方 (下の「main を替える規則」)。`line` は `--line`・`--deep-plies` で決め、`propagated` は値の出どころで決める |
| `--single-enqueue-out PATH` | — | `--switch-rule propagated` で、1 位の値が 1 段なので替えなかった局面ごとに、その手を伸ばす `tree enqueue --from` 用 JSON Lines |
| `--single-depth N` | `6` | キューの行の段数（1〜20、--single-enqueue-out が必要） |
| `--single-priority N` | `100` | キューの行の priority の基準。並べた順位 (0 始まり、99 で頭打ち) を足す（0〜999901、--single-enqueue-out が必要） |
| `--single-max N` | — | キューの行の数の上限 (並べた順で先から)（--single-enqueue-out が必要） |
| `--single-opp-n N` | `3` | キューの行の相手の手の数 (1〜8)（--single-enqueue-out が必要） |
| `--single-stop CP` | `300` | キューの行の打ち切り値 (1〜30000)（--single-enqueue-out が必要） |
| `--single-rounds N` | `3` | キューの行の読み直し回数 (0〜10)（--single-enqueue-out が必要） |
| `--single-draw-black CP` | `-70` | 先手番で循環に入る手の値 (-30000〜30000)（--single-enqueue-out が必要） |
| `--single-draw-white CP` | `70` | 後手番で循環に入る手の値 (-30000〜30000)（--single-enqueue-out が必要） |
| `--single-tag VALUE` | `single` | キューの行の id `<tag>_<根の手数>_<局面の hash>_<b\|w>` に入れる名前 ([A-Za-z0-9_-] の 1〜40 文字)（--single-enqueue-out が必要） |
| `--exclude-queue PATH` | — | 繰り返し可。既に積んだ木のキュー (`master walk --exclude-queue` と同じく id ごとに最初の行の根と own に固定して game を合わせ、最後の行の段数が 0 なら使わない)。直接の読みの手を、その局面の手番の側で `game` の depth 手以内に指す木 (段数 depth の局面は伸ばさないため) か、その手を指した後の局面を根 (`roots` を含む) に同じ側で読む木があれば、その手を行に入れない。手が全部除かれた局面は行を出さない。局面を根にしただけの木 (`game` にその手が無い) では除かない（--single-enqueue-out が必要） |
| `--walk-table PATH` | — | 繰り返し可 (重みは足す)。`master walk --table` の表 (`side`・`weight`・`moves` の列を使う。先手・後手の両方を含めてよい)。`--single-enqueue-out` の行の重みを辿りの重みにする (下の「main を替える規則」)（--single-enqueue-out が必要） |
| `--single-min-weight X` | `0.0` | `--walk-table` の重みがこの下限未満の局面は行にしない（有限の非負数、`--walk-table` が必要） |
| `--single-priority-band W=P` | — | 重みの下限 W（有限の非負数）と優先度 P（0〜1000000）。重み以下の W のうち最大のものを使い、該当しなければ `--single-priority` と順位で決める（`--walk-table` が必要、繰り返し可、W の重複不可） |
| `--deep-plies N` | — | `--switch-rule line` だけ。差が正で `--line` 未満でも、main と 1 位の手を指した後から、元データの main が両方とも N 手以上続けば表・置換の対象にする。N は 1 以上。直接のキーが無ければ反転キーでも続きを辿り、同じ局面に戻ったら止める |
| `--deep-opp-freq PATH` | — | 相手のよくある応手も継続判定に含める頻度定跡 (YaneuraOu 形式 .db) |
| `--deep-min-games N` | `3` | 継続判定で辿る相手の手の count (局数) の下限（--deep-opp-freq が必要） |
| `--demote-line CP` | `100` | alt の降格・bench の復帰に使う差の閾値 (1 以上)。点検・main 置換の `--line` とは独立 |
| `--draw-value-black CP` | `-70` | 先手を自分として解くときの千日手の値。対局の `DrawValueBlack` に揃え、明示を勧める |
| `--draw-value-white CP` | `70` | 後手を自分として解くときの千日手の値。対局の `DrawValueWhite` に揃え、明示を勧める |
| `--out-db PATH` | — | 値の分かる main・alt の手と、読みの値の無い bench の手 (合流手の行など) のうち伝播のグラフに入って値の付いた手を載せた、伝播後の値つき `.db`。手の行の depth の列は値の出所 (1 は手の読みの値、2 は行き先の局面から伝播した値。下の説明) |
| `--refutation-table PATH` | — | 反駁の表 (TSV) の出力先 (下の「反駁の点検」) |
| `--refutation-margin CP` | `1` | 反駁の線。伸ばしていない手の最善が伸ばした手の最善をこの値以上上回る局面を出す (1 以上) |
| `--enqueue-out PATH` | — | 反駁の局面を読み足す、`book_mine tree enqueue --from` に渡す行 (JSON Lines) の出力先 |
| `--refutation-depth N` | `2` | キューの行の `depth` (0〜20) |
| `--refutation-max N` | — | キューの行の数の上限 (表の順で先から) |
| `--priority N` | `100` | キューの行の priority の基準 (`borrow cut` の `--priority` と同じ意味)。表の順位を足す（0〜999901） |
| `--fill-replies` | off | 元データに無い相手の手番の局面を補って伝播する (下の「伝播の仕方」)。`--apply`・`--demote-alts`・`--revive-bench` とは併用不可 (確認だけの場合も含む)（--apply と併用不可） |
| `--bridge-replies` | off | `--fill-replies` と違い、読みの値のある手の行き先を補い、その手の読みの値を残して伝播する (下の「伝播の仕方」)。`--apply`・`--demote-alts`・`--revive-bench` と併用でき、点検・main の置換・降格・復帰を補った伝播の値で決める。読みの値の無い手の行き先は補わない。`--fill-replies` とは併用不可（--fill-replies と併用不可） |
| `--opp-records` | off | 相手の手番の record のうち、evals に読みの値がある手も伝播に使う。自分の手番の record は除外し、反転した局面へ辺を張らない。role は変更しない。元データに record だけを持つ相手の手番の局面には、着く手の読みの値のうち手を指した側に一番悪い値を、record に無く、行き先が伝播の局面に無く、行き先からどの応手も伝播の局面に着かない (`--bridge-replies` に補われない) 合法手 1 つ (生成順の最初) の値として置くので、手の値は読みの値と record の先の値の悪い方になる。置ける手が無い局面の record は伝播に使わない (読みの値がそのまま効く)。`--bridge-replies` の有無によらない。合流手のある局面で `--opp-joins` を併用するときは、下記の「相手の合流手」の上限の規則を使う |
| `--opp-bench` | off | 相手の手番の bench (控え) のうち、evals に読みの値がある手も伝播に使う。規則は `--opp-records` の record と同じ (bench だけを持つ相手の手番の局面の扱いも同じ) で、`--opp-records` と併用できる。role は変更しない |
| `--opp-joins` | off | 相手の手番に、元データの局面へ直接合流する合法手を加えて伝播する。下記の「相手の合流手」を参照 |
| `--with-bench` | off | 先手番・後手番とも bench (控え) と record (不要な不成を除く) を伝播に使い、両方の手番を 1 つのグラフで解く。下記の「両方の手番を 1 つのグラフで解く」を参照。`--opp-records`・`--opp-bench`・`--opp-joins` とは併用不可（--opp-records・--opp-bench・--opp-joins と併用不可） |
| `--with-joins` | off | 先手番・後手番とも、元データの局面へ直接合流する合法手を伝播に使い、両方の手番を 1 つのグラフで解く。`--revive-bench` で合流手を全部追加し、`--apply` で元データに保存する (役割は値で alt か bench)。`--with-bench` と一緒に指定する。`--opp-records`・`--opp-bench`・`--opp-joins` とは併用不可（--with-bench が必要、--opp-records・--opp-bench・--opp-joins と併用不可） |
| `--bridge-table PATH` | — | `--bridge-replies` で、main の値が補わないときより `--line` 以上悪くなった局面の表 (TSV)（--bridge-replies が必要） |
| `--bridge-enqueue-out PATH` | — | bridge の各局面を根にし、手番側を自分として main を必ず伸ばす `tree enqueue --from` 用 JSON Lines。`--bridge-replies` が必要。`--bridge-table` は省略可（--bridge-replies が必要） |
| `--bridge-depth N` | `6` | 木の段数（0〜20） |
| `--bridge-max N` | — | キューに出力する行数の上限 |
| `--bridge-priority N` | `100` | 優先度の基準（0〜999901）。既存キューで覆われた局面を除いた表の順位（0 始まり、最大 99）を足す |
| `--bridge-opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）。省略時は `opts` に書かず、受付の既定に従う |
| `--bridge-stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--bridge-rounds N` | — | 読み直しの回数（0〜10）。省略時は `opts` に書かず、受付の既定に従う |
| `--bridge-draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--bridge-draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--bridge-exclude-queue PATH` | — | 繰り返し可。指定順に読み id ごとの最後の行を採用。深さが下限以上、own が局面の手番側を含む active な行の root・roots と同じ局面をキューから除く。表には残し、hold だけで覆われた局面は除かない |
| `--bridge-exclude-min-depth N` | `6` | 既存キューの行を除外判定に使う段数の下限 |
| `--opp-freq PATH` | — | 反駁・bridge の出力の重み。`master rejoin` と同じ意味 (`--min-weight` は表・キューから落とす下限)。`--opp-freq` は反駁・bridge・`--single-enqueue-out` の出力と一緒に使う |
| `--min-games N` | `3` | 相手の指し手の頻度を使う局面と手の最低局数 |
| `--max-ply N` | `80` | 重みを求めるために初期局面から辿る手数の上限 |
| `--weight-floor X` | `1e-5` | これ未満の重みの局面で辿るのを止める（0 以上） |
| `--min-weight X` | `0.0` | 表・キューに出す局面の重みの下限（0 以上） |
| `--opp-book PATH` | — | 重みの辿りで、`--opp-freq` の局数が足りない局面 (と局数の少ない手に行く分) を大きい定跡の手で指す。`master rejoin` と同じ意味（--opp-freq が必要） |
| `--opp-book-diff CP` | `30` | 大きい定跡で最善の値から許す差の上限（0 以上）（`--opp-book` が必要） |
| `--opp-book-best X` | `0.9` | 最善手全体の重み（0〜1）。同値の最善手で等分し、残りを差の上限内の他の手で等分する。最善手しかなければ全体で 1（`--opp-book` が必要） |
| `--opp-book-first` | off | 相手の手番で大きい定跡を先に引き、局面があればその手だけで指す（`--opp-book` が必要） |
| `--threads N` | `0` | スレッド数 (0 = 全コア)。結果はスレッド数によらない |

逆伝播の保証検査で「千日手へ逃げられる」などのエラーや「反転キーで合流した」衝突が出た場合、エラーには該当局面の総数と先頭 5 局面のキーを表示します。反転衝突では `(保存 -15・反対 -16)` のように各向きの値も表示します。値はそれぞれの向きの手番の側から見た値です。対局で定跡を直接のキーだけで引くなら、`master cycles`・`master rejoin`・`borrow value` は `--direct-lookup` で反転キーの衝突では止まりません。それ以外で、木の登録によって発生した反転キーの衝突は、`tree register --auto-skip-flip` で除く局面を自動で探せます。手で直す場合は、登録前の元データを用意し、エラーに出たキーだけ (値の括弧は除く) を 1 行ずつ `skip.txt` に書いて `tree register --skip-keys skip.txt` で登録し直し、再度 `master audit` を実行してください。6 局面以上ある場合や、新たに問題が見つかった場合は除外キーを追加して繰り返します。指定局面の子の局面 (木の先) の行は今までどおり足されます。列挙された局面が木の行ではなく既存の元データの局面なら、反転キーも木に無い限り「指定したが木に無かった局面」に数えられ、`--skip-keys` に書いても解消しません。原因は木が足した先の局面の手にあるため、別に調べる必要があります。除外した局面が再登録の後も同じエラーに列挙されるときも、原因はその先の局面の手にあります。除外は既存の行を削除しないため、既に登録済みの元データに同じ指定で再登録するだけでは問題の行は取り除けません。

```bash
book_mine master audit --master moves.tsv --table audit.tsv \
  --draw-value-black -70 --draw-value-white 70 [--switch-rule line [--line 40] [--deep-plies N] | --switch-rule propagated [--single-enqueue-out single.jsonl [--exclude-queue queue.jsonl]... [--walk-table walk.tsv [--single-min-weight 0.001] [--single-priority-band 0.05=1]...]]] [--opp-records] [--opp-bench] [--opp-joins] [--with-bench] [--with-joins] [--out-db audited.db] [--fill-replies | --bridge-replies [--bridge-table bridge.tsv] [--bridge-enqueue-out bridge.jsonl]] \
  [--refutation-table refutation.tsv] [--enqueue-out refutation.jsonl] \
  [--opp-freq strong_games.db --min-weight 0.001] [--schema schema] \
  [--apply --since TAG] [--replace-curated] [--demote-alts] [--revive-bench] [--demote-line 100] [--bad-eval -150]
```

定跡の元データの表 (上の 13 列) の main・alt の成れる角・飛・歩の不成を `record` にしてから (上の「成れる角・飛・歩の不成」、`--apply` のときだけ保存)、読みの値を `book_backprop` と同じ後退解析で伝播し、main が伝播後の 1 位から `--line` 以上負ける局面を点検の表に書きます。`--apply` を省くと元データは書き換えません。出力先の親ディレクトリが無ければ作ります。出力先が元データ・頻度の定跡・schema の表と同じファイル、または出力先どうしが同じファイルなら止まります。`key` が正規の SFEN の表記 (持ち駒の並びなど) でなければ止まります (`book_backprop` は正規でない key の局面に子局面の辺を張らないため)。

bridge の表とキューは、重みがあれば手番側を自分とした到達重みの大きい順、同じなら main の悪化量の大きい順、さらに同じなら key 順です。重みが無ければ悪化量、key の順です。表の末尾の `weight` 列は、重みを指定しない場合は空欄です。除外キューとの出力先の衝突も拒否します。キュー出力時は「補った切れ目のキューの行: N (除外 M)」を表示します。

`--out-db` は同値の -1 補正後の値を書きます。手の行の depth の列には値の出所を書きます。1 はその手の読みの値 (行き先の局面に値の分かる手が無いか、`--bridge-replies`・`--opp-joins` で補った局面に残した読みの値が行き先の 1 位)、2 は行き先の局面から伝播した値です。読みの値の無い bench の手の depth 1 は、その手自身の読みではなく、行き先の補った局面に残した読みの値 (その局面へ着く読みの値のある手の値) が 1 位であることを表します。判定は `--switch-rule propagated` の値の出所と同じです。手番側の値を下げるので、評価値では後手の手が 1 高くなることがあります。点検の表と main の置換判定は、補正を戻した値で main と 1 位を比べ、同じ値なら main を保ちます (補正は出口まで短い手を残すので、そのまま比べると同値の局面で main が替わり、木ごとに main が行き来します)。`--apply` は、点検の表に入った局面のうち、現在の main の source が置換可能、かつ 1 位の値の由来が `propagated` の局面だけを替えます。直接の読みだけの `eval` は通常替えません。`--opp-joins` で加わる置換条件は下の「相手の合流手」を参照してください。curated の行が 1 行でもある局面は、bench・record も含めて、`--replace-curated` が無ければ替えません。既存の alt を main にして元の main の tier を引き継ぎ、元の main は alt・wide にします。両方の note にタグと変更理由を追記し、curated を外した場合も記します。`evals` とその他の列は変更しません。`--schema` による各行の語彙と読み条件の検査は、`--apply` の有無によらず行います。

`--opp-records` / `--opp-bench` は RAMU の側を固定した別々のグラフで解きます。自分の指す手は main・alt、相手の手は指定した record・bench も含みます。`--out-db` には各局面で手番側を RAMU とした結果だけを載せるため、親の手と、子の局面の DB の最善手は異なる側のグラフの値です。相手の record・bench の値や、その先で効く自分側の指さない手が異なるので、一致するとは限りません。同じ側のグラフ内では、同値補正前の親の手の値は、相手の record・bench を含む子の最善値を符号反転したものです。循環の成分全体を一律の値にはせず、出口と千日手の選択を後退解析で解きます。千日手 -70 / +70 は各自の側から見た値で、どちらも評価値では -70 です。

#### 両方の手番を 1 つのグラフで解く

`--with-bench`・`--with-joins` は、bench と合流手を手番によらず使い、先手番・後手番を 1 つのグラフで解きます。`--opp-bench`・`--opp-joins` のように手番ごとに別のグラフ (先手番の局面は後手番の局面にだけ bench・合流手を足したグラフ、後手番の局面はその逆) で解かないので、`--out-db` の手の値は、同値の -1 補正を除いて行き先の局面の最善値の符号を反転した値になります。ただし `--out-db` は読みの値のある bench、record、元データに行の無い合流手を書かないので、行き先の局面の値をそうした手が決めていると、書いた手の中の最善とはずれます。`--revive-bench` でそうした手を alt にした後の点検ではそろいます。戻さない手 (curated の局面で `--replace-curated` が無い、source が置換不可、成れる角・飛・歩の不成) が最善の局面は残ります。千日手の値 -70 / +70 はどちらも評価値では -70 なので、1 つのグラフでも両方の手番で同じ意味です。 `--draw-value-white` が `--draw-value-black` の符号を反転した値でないと、循環の中の手の値はそろいません。反転した局面へは辺を張りません (千日手の値が先後で違うと、反転キーで合流した局面の行が両方の向きの値を保てないため)。

- `--switch-rule propagated` では、同値でも伝播が残した手 (同値の -1 補正を受けない手、保証の検査を通った手) を 1 位とみなし、main が -1 した同値の手なら替えます (`tree register --with-bench` も同じ)。-1 した同値の手は保証の外で、main に残すと相手に千日手へ逃げられる循環を指し得るためです。このとき点検の表と `--single-enqueue-out` には差 0 の行も出ます。
- `--with-bench` は bench と record を読みの値の有無によらず加えます。読みの値の無い手は、行き先の局面の値が分かれば値が付きます。record も対局では相手が指せるので、record の手で閉じる循環も保証の検査に入れるために加えます。成れる角・飛・歩の不成の record は加えません。
- `--out-db` には main・alt の手に加えて、`evals` が空の bench の行の手 (`--revive-bench --with-joins` で足した合流手の行など) のうち、伝播のグラフに入って値の付いた手を載せます。グラフに入るのは、`--with-bench` で加えた bench と、`--bridge-replies`・`--fill-replies` で補った局面の応手に当たる bench です (後者は `--with-bench` なしでも入ります)。行き先は元データの局面のほか、補った局面のこともあります。値はグラフの手の値そのもので、main・alt の手と同じく手を指す側から見た同値の -1 補正後の値、depth の列も同じ規則です。行き先の値が分からない手は載せません。main・alt の無い局面も、載せる手があれば局面の行を書きます。載せる手は `--apply` の有無で変わりません。`--apply`・`--demote-alts`・`--revive-bench` の無い実行では、この手を探すために元データをもう一度流し読みします (bench の手がグラフに入らない実行では読みません)。載せる手は一時ファイルで局面キーの順に並べるので、元データの行の並びによらず表は局面キーの順です。役割は伝播した時点のものを使い、`evals` のある bench と record の手は載せません (表を使う側は、表に無い手を伝播の対象外とみなすため)。`--with-bench --revive-bench` が伝播の前に bench にした record の行は、`evals` が空なら載ります。元データの行に無い合流手 (同じ実行で足す行を含む) も載せず、次の点検から載ります。
- `--with-joins` は、元データのすべての局面 (bench・record だけの局面を含む) で、指した後の直接のキーが main・alt のある局面になる合法手のうち、まだ行の無い手 (bench・record の行の手と、成れる角・飛・歩の不成も除く) を加えます。値は行き先の伝播値です。
- 相手の手番に上限 (下の「相手の合流手」) は置きません。
- 要約の「非合法手」は、`--with-bench` では bench の手も含めて数えます。
- main の値が分からない (読みの値も行き先の局面の値も無い) 局面でも、bench・合流手に値があれば、1 つのグラフではその手が局面の値を決めます。値の無い main のままだと、書き出しで局面の値を決めた手を指さずに定跡を出るので、`--switch-rule propagated` では値の分かる手の 1 位を main にし、元の main を alt にします (1 位が直接の読みでも替えます。要約の「値の分かる手の 1 位を main の置換候補にした局面」)。`--revive-bench` は、main・alt に基準の値が無いこうした局面では、値の分かる手 (main・alt・戻せる bench・合流手) の最善を基準にして bench と合流手を戻し、選び直しでは 1 位が直接の読みでも main にします。
- `--with-joins` は `--with-bench` と一緒に指定します。bench で足した合流手も、次の点検から伝播に使うためです。
- 局面の値を決める手が書き出しで指せる手になるよう、`--revive-bench` は bench が main・alt の最善より良ければ値や差によらず alt に戻します。`--with-joins` と併用すると、合流手を全部 `source=read`・`tier=wide` の行で元データに足します (`--apply` なしでは件数だけ確認します)。役割は値で決め、同じ基準 (最善より良いか、値が `--bad-eval` より大きく差が `--demote-line` 未満) を満たす手を alt、それ以外を bench にします。main・alt の無い局面、curated の局面 (`--replace-curated` が無いとき)、行き先の値が分からない手は bench です。成れる角・飛・歩の不成は足しません。1 つのグラフでは bench と合流手が初めから伝播に入っているので、alt に戻した手と足した手を含めて同じ実行で解き直し、main を選び直します (表・`--out-db`・`--single-enqueue-out` は選び直す前の伝播から書きます)。`--demote-alts` の降格は選び直した後の main と解き直した値で判定します (1 つのグラフでは役割を替えても手の値は変わりません)。循環に入る合流手も除きません。循環は伝播の後退解析と保証の検査で扱います (下の「相手の合流手」の、合流手を含む循環内の main の置換候補は調べません)。
- `--with-joins` と `--revive-bench` を併用するときは、schema に source `read` が要ります。
- `--with-bench` と `--revive-bench` を併用すると、成れる角・飛・歩の不成でない record の行を bench にしてから (source の保護と curated の扱いは控えを戻すのと同じ)、bench を戻す判定にかけます (note に `<since>: 循環は伝播で扱うので record から bench`)。循環を伝播の保証の検査で扱うので、循環を塞ぐための record は使いません。

#### 相手の合流手

`--opp-joins` は、bench・record の行しかない局面も含め、元データの局面で相手の全合法手を調べます。指した後の直接のキーが main・alt のある局面にあり、相手の応手としてまだ伝播に入っていない手を合流手として加えます。指定していない role や `evals` が空の bench・record の手も対象です。値は行き先の伝播値を使います。読みも値に届く辺も循環も無い行き先は、値が不明なため伝播の対象外です。`--bridge-replies`・`--fill-replies` で補った局面は合流手の出発点・行き先とも対象外です。

main・alt が無い相手の局面では、伝播に残る合流手と bench・record で覆いきれない合法手があれば、着く手の読みの値のうち手を指した側に最も悪い値を上限として残します。この値は `--bridge-replies` と併用しても固定です。全合法手の値が分かる場合や、着く手に読みの値が無い場合は上限を置きません。

伝播に入る合流手が見つかれば、先後それぞれを自分として解き、既存の行も含めて直接の辺だけを張ります。`--bridge-table` と `--bridge-enqueue-out` の比較にも、補完した側と同じ解き方を使います。自分の手は元データの main・alt から選びます。合流手は元データと `--out-db` のいずれにも書きません。

合法手で定跡へ合流する辺を補います。audit の補完は相手の手番に限ります。読みの無い循環にも後退解析で値を付け、側ごとの千日手の値と連続王手の負けを使います。保証検査は、解いた側の選択に対し、合流手を含むグラフ内の相手の全応手を辿ります。危ない同値手を保証手に絞っても値を保てない場合は出力前に止まります。

合流手を含む循環内の main に対し、千日手の値を上回り、同値補正後に main より良い手があれば、点差や値の由来にかかわらず置換候補にします。main で自分の連続王手の循環に戻れる場合は、千日手の値以下でも補正後の最善手が main を上回れば候補にします。同値補正前の値を表に出すので、差が 0 の行も出ます。`--apply` で替える際は source と curated の保護を適用します。要約には、伝播に入った合流手の先手番・後手番別の手数、合流手のある局面数、合流手が 1 位になった局面数 (同率を含む)、循環内の main の置換候補数を出します。伝播に入った合流手が 0 手ならこの追加集計は省きます。`master cycles`・`master rejoin`・`tree register` にはこの指定はありません。

頻度定跡を省略した場合の `--deep-plies` の継続手数には、最初の main・1 位の手を含めず、その先の元データで role が main の手だけを数えます。伝播後の最善手や `--fill-replies` で補った手は辿りません。指定時は、線未満でも対象にした局面数を先手番・後手番別に要約へ出します。
`--deep-opp-freq` 指定時は、点検する局面の手番側を自分として、自分の手番では main だけ、
相手の手番では main と頻度定跡の count が `--deep-min-games` (既定 3) 以上の全応手を辿り、
最短の継続手数で判定します。最初の手は数えず、`--deep-plies N` の N 手で打ち切ります。
相手の手を指した先に自分の main がなければ相手の 1 手分だけ数え、循環はそこで止めます。
頻度定跡は読み込み時に下限以上の手だけを残し、局面キーと指し手だけを保持します。
直接キーがなければ反転キーを検索します。
元データも直接キーがなければ反転キーを引き、手を元の座標に戻して辿ります。
`--deep-opp-freq` には `--deep-plies`、`--deep-min-games` の明示指定には `--deep-opp-freq` が必要です。
根の手が非合法ならエラーとし、頻度定跡の非合法な応手はその手だけを飛ばします。
使用した頻度定跡のパスを標準出力の要約に出します。省略時の判定・出力は変わりません。

通常の点検と反駁出力 (`--refutation-table` / `--enqueue-out`) は、元データを 1 回読み、record を含む全行の局面キーと手の重複を検査します。record・bench 行は数えて列を破棄し、main・alt 行、重複検査用の局面キーと手、curated の保護に必要な局面キーを保持します (`--opp-records` では record 行、`--opp-bench` では bench 行も保持します)。`--opp-joins` では bench・record しかない局面のキーと手数も合流手の探索に使います。`--apply`・`--demote-alts`・`--revive-bench` のいずれかを指定した場合は全行を保持します。

`--apply` は開始時に全行を一度読み、key と move の組で更新します。保存前に表の整合性を検査し、ファイルのバイト列を読み直して、開始時と異なれば保存を拒否します。保存は原子的に行い、見出し・列順・行順を保持し、改行は `master cycles --apply` と同じく LF に統一します。master の書換えに共通のロックはなく、バイト比較後から保存までの変更は検出できません。`master add`・`tree register --apply`・`master cycles --apply`・`borrow value --apply`・`master audit --apply` など、master を書き換えるコマンドは一度に 1 つだけ実行してください。

置換する局面の先手番・後手番別の数、うち元の main が curated の数、curated なので替えなかった局面、source が置換対象でない数、1 位が伸ばしていない手なので替えなかった数を出します。対象の手の行が無いか bench・record だった場合も、替えずに数を出します。`--apply` が無ければ「確認だけ (--apply なし)」として同じ判定の件数を出します。点検の表・`--out-db`・反駁の表・キューは、すべて書き換え前の状態に基づく出力です。

main・alt の役割を交換しても、局面の値は変わらないため、main の置換は一度の伝播で判定できます。この説明は役割の交換についてであり、alt を bench にして伝播対象から除く処理には当てはまりません。

`--demote-alts` は main の置換、`--revive-bench` の控えの復帰と合流手の追加、main の選び直しの後に、全局面の alt を次の条件で bench (控え) にします。値は点検で求めた手ごとの伝播値 (選び直したときは解き直した値) を使い、同値の -1 補正を戻して比較するため、同値の手を差だけで降格しません。判定を役割の替わった後にするのは、同じ元データにもう一度 `master audit` をかけても降格が増えないようにするためです。

参照する最善値は、由来が `propagated` の手と main (この実行で置き換えた後の main。由来を問わない) のうち最大の値です。伸ばしていない alt の 直接の読みは参照に使いません。参照値が無い局面は降格を見送ります。

- (a) 手番側からの値が `--bad-eval` 以下、かつ参照する最善値より厳密に低い。同値は残し、最善値自体が `--bad-eval` 以下でも、より悪い alt は降格します。
- (b) 参照する最善値との差が `--demote-line` (既定 100) 以上。両方の条件を満たす手は (b) に数えます。

互角の範囲では 40〜70 の差は評価の揺れに収まるため、差による降格は明確に悪い 100 以上を既定にします。`--bad-eval` 以下の手は引き続き条件 (a) で降格します。点検と main の置換には `--line` (既定 40) を使います。

main は降格せず、record は変更しません。この実行で main から alt に替えた手、控えから戻した手、足した合流手も、他の alt と同じ条件で降格します (同じ実行で bench から alt、alt から bench と替わった行は、note に両方を追記し、復帰と降格の両方の数に入ります。alt で足してすぐ降格した合流手も「元データに足す合流手: alt」と降格の両方の数に入ります。値の分からない元の main を値の分かる手に替えた局面では、alt にした元の main が「値が不明」に数えられます)。`--with-bench` の無い実行で控えから戻した手は、その実行の伝播に入っていないので降格の判定にかけません。curated の行が 1 行でもある局面は、bench・record も含めて、`--replace-curated` が無ければ降格せず、その局面数を別に出します。値が不明な alt と schema で置換不可の source の降格候補は残し、別々に数えます。tier・evals などは変更せず、note に `<since>: 伝播後の値が悪いので alt から bench (控え) (基準との差 N / 値 V / demote-line D / bad-eval B)` (基準は伸ばした手と main の値の最大) を追記します。降格する alt の数は手番別・理由別に出し、判定に使う demote-line と bad-eval も表示します。`--demote-alts` だけなら元データは保存せず、main の置換候補も考慮した件数を確認できます。`--demote-alts` と `--fill-replies` は、確認だけの場合も併用できません。

`--revive-bench` は、開始時に bench だった手を判定します。控えの手は伝播グラフに加えず (`--with-bench` では加えたグラフで)、子局面 (直接の局面が無ければ先後反転した局面) への辺を、その手を指す側の千日手の値で解いた後退解析の結果から評価します。先後で千日手の値が違う場合、子局面の最善値を単純に反転した値とは異なります。子局面の値が無ければ、その手の読みの値を使います。値が分かり、降格と同じ基準の最善値より大きいか、`--bad-eval` より大きく最善値との差が `--demote-line` (既定 100) 未満なら alt に戻します。最善値より良い手は、値が `--bad-eval` 以下でも戻します (伝播がその手を辿るので、戻さないと局面の値を決める手を書き出しで指せないため)。基準値が不明なら戻しません (`--with-bench` と `--switch-rule propagated` では、main・alt の基準が無い局面で値の分かる手の最善を基準にします)。その局面で指せない手 (非合法手) は戻しません。

main・alt の無い局面 (行が bench・record だけの局面) は、伝播が main・alt だけを辿るので行き止まりになり、手前の手に読んだ時点の値が残ります。`--revive-bench` は伝播の前にこの局面の bench を戻します。判定は不要な不成を record にした後に行うので、それで main・alt が無くなった局面も含みます。`--replace-curated` が無ければ curated の行がある局面は変えません。source が置換可能で curated でなく、読みの値があり、指せる手で、不要な不成でない bench のうち、読みの値の 1 位 (同値なら元データで先の行) を main に、残りを alt にします。bench の値は読んだ時点のもので、先を読み足した後の順位とは限らないため、ここでは差で振り分けません。同じ実行の伝播は戻した手の先を辿るので、bench だけの局面が続いていても 1 回でつながり、局面の値は main・alt の伝播後の値の 1 位になります。役割は同じ実行で次のように選び直されます。`--demote-alts` は伝播後の値で悪い alt を bench に戻します。`--switch-rule line` は伝播後の値で main を置換します。`--switch-rule propagated` は、戻した main の値が直接の読み (行き先に値の分かる手が無い) でも、伝播した alt が上回れば置換します (他の局面と同じ規則)。この場合も局面の値は伝播後の 1 位なので、手前の手に読んだ時点の値は残りません (版の手順では `--demote-alts` と併用します)。戻した手は開始時から main・alt だったものとして降格の対象になり、note に `<since>: main・alt の無い局面なので bench から main` (または `alt`) を追記します。先手番・後手番別の件数を出します。record だけの局面 (`--with-bench` では record を先に bench にするので、値のある手があれば戻します) と、戻せる bench が無い局面は変えません。schema の source 保護と `--replace-curated` は降格と同じです。`--replace-curated` があっても、その局面に curated の main がない curated の控えは復帰させず、別に件数を出します。note に `<since>: 値が戻ったので bench から alt (基準との差 N / 値 V / demote-line D / bad-eval B)` を追記し、先手番・後手番別の件数を出します。開始時に main・alt だった手は復帰させないので、同じ実行で降格した手は復帰しません。`--with-bench` で戻した手は、同じ実行で戻した手や合流手が main に選び直されて基準が上がると、その後の `--demote-alts` で降格することがあります。`--with-bench` の無い実行で戻した手はその実行の伝播に入っていないので、その手を main に選ぶこと、その手を基準にした降格、手前の局面の値の変化は次の点検で反映されます。手前の局面の値が変わると、その局面で降格した手が次の点検で戻ることもあるので、同じ元データに続けてかけると、つながった局面の段数に応じて何回か変わり続けることがあります (`--with-bench` では手の値が役割によらないので 1 回で落ち着きます)。保存には `--apply` が必要です。`master cycles --apply` による循環防止の降格先は引き続き record です。

伝播の仕方:

- 既定では main・alt の手だけを使います。`bench`・`record` (指さない手) は除きます。`--opp-records`・`--opp-bench` を指定したときだけ、下記の規則で相手の record・bench を加えます。
- 手の値は `evals` の平均 (0.5 は偶数の側へ丸める) です。値は手番の側から見た値です。
- 値の分かる手は、読みの値のある合法手と、book 内の子局面 (直接、または先後反転した局面) に値の分かる手がある手です (読みの値の無い手が続く線も、先に読みの値があれば分かる手になります)。分からない手は伝播にも、1 位の候補にも、main との比較にも使いません。
- 伝播は `book_backprop --merge replace --skip-unusable-moves` と同じです。book 内に子局面のある手は子局面からの値、無い手は読みの値になります。
- `--fill-replies` を渡すと、読みの値の無い手 (多数手など) を指した後の局面が元データに無ければ (先後反転した局面も無ければ)、その局面を、相手の合法手のうち元データの局面に着く手だけを持つ相手の手番の局面として補います。元データは自分の手番の局面にしか行を持たないことが多く、補わないと先の局面の読みの値が相手の手番の局面で途切れるためです。補った局面の値は定跡に入っている応手だけで決まるので、定跡に無い応手を見ない分だけ自分の側に甘い値です。この甘さは補った局面の上の局面の最大値を通って、さらに上の局面へ伝わります。読みの値のある手が直接か反転で着く局面は補いません (全ての応手を見た読みの値を直接は置き換えない)。反転した局面が元データにある局面へは応手を張りません (千日手の値が先後で違うと、反転で合流した局面を含む循環を伝播できないため)。補った局面そのものは点検の表に出しません。`--out-db` には、元データにある `evals` が空の bench の手が補った局面の応手に当たって値が付いた場合に限り、その局面と手を書きます。また、補った局面を通って付いた値 (上の局面の読みの値のある手に伝わった値も含む) は、表・`--out-db`・反駁の点検 (`--refutation-table`・`--enqueue-out`) に普通の伝播の値として入り、区別されません。補った局面を通って、千日手の値が先後で違う循環に反転で合流すると止まることがあります (「反転キーで合流した…」のエラー)。そのときは `--fill-replies` を外してください。`master rejoin`・`master cycles`・`master hold-early`・`master export`・`borrow`・`tree register` の伝播では補いません。
- `--bridge-replies` を渡すと、`--fill-replies` と違い、読みの値のある手の行き先を補います (読みの値の無い手の行き先は、上限を付けられず甘くなるので補いません)。元データが自分の手番の局面だけを持つ区間 (外部定跡から借りた行など) では、手の値はその手を登録したときの読みの値のままで、先の局面の値が手前に伝わらないためです。補った局面には、着く手の読みの値を、元データの局面にも反転した局面にも着かない合法手 1 つ (生成順の最初) の値として残します。読みの値は相手の全部の応手を見た値で、相手は手を指した側に悪い方を選ぶので、手の値は読みの値と、定跡の応手の先の値の悪い方になり、読みの値より甘くなりません。同じ局面に読みの値のある手が複数の局面から着くときは、手を指した側に一番悪い読みの値を残します (同じ局面に読みの値の無い手からも着けば、その手にも同じ値が効きます)。残す合法手は、補う候補の局面とその反転にも着かないものに限ります (着くと残した値が補った局面の値で置き換わるため)。残す先の合法手が無い局面は補いません。補う伝播では反転した局面へ辺を張りません (直接の子局面が無い手は、反転した局面があっても読みの値を使い、点検・置換・降格・復帰もその値で判定します。読みの値の無い手は値の分からない手になります)。補った辺が反転で合流する局面を千日手の値が先後で違う循環に入れると、1 行で両方の向きの値を表せず止まるためで、これにより千日手の値は対局と同じ (先後で違う値) のまま流せます。要約に、補った局面の数と、そのうち読みの値を残した局面の数を出します。`--apply` と併用すると、点検の表・main の置換・`--demote-alts`・`--revive-bench` は補った伝播の値で決まります (`--revive-bench` の控えの手の値も、直接の子局面が無ければ反転した局面を使わず読みの値で判定します)。`master rejoin`・`master cycles`・`master hold-early`・`master export`・`borrow` の伝播と、`--bridge-replies` を付けない `tree register` の比べる伝播は補わないので、後の登録で main を補わない値で選び直すことがあります (版の手順では登録の後に audit を流すので、最後は補った値で決まります)。
- `--opp-records` を渡すと、先手用と後手用に分けて伝播します。先手用では後手番の record を相手の手として加え、先手番の record は除外します。後手用では先手番の record を加え、後手番の record は除外します。record は `evals` の読みの値 (複数あれば通常と同じ平均) がある手だけを使い、その先に子局面があれば値を伝播します。読みの値の無い record は、子局面があっても使いません。record だけの局面も相手の応手として使えます。点検・main の置換・alt の降格・bench の復帰・各出力の値には、局面の手番に合う伝播を使います。record 自体を main・alt に戻したり、`--out-db` に出したりはしません。`--bridge-replies`・`--deep-plies`・`--deep-opp-freq` などと併用でき、`--bridge-table` の比較元も同じ record の規則で伝播します。千日手の値は既存の規則に従います。`--opp-records` のときは反転した局面へ辺を張らないため、反転先の record や main・alt の値は使いません。要約には、合法かつ読みの値のある record を相手の手として使った手数と局面数を別に表示します (同じ局面の複数の record は一局面)。使った record は「bench・record (除外)」から差し引き、「非合法手」は main・alt の非合法手だけを数えます。循環の件数は先手用・後手用の伝播の合計です。省略時は main・alt だけを使い、要約も変わりません。他のサブコマンドの伝播には影響しません。
- `--opp-bench` を渡すと、上の `--opp-records` の record と同じ規則で、相手の手番の局面の bench (控え) のうち読みの値がある手を相手の手として加えます (自分の手番の bench は除外、反転した局面へ辺を張らない、bench だけの相手の手番の局面には着く手の読みの値を残す)。控えは「自分が指さない手」ですが、相手はその手を指せるので、控えの先を深く読んだ値を手前の局面に伝えるための指定です (`tree register --bench-expanded` が、木で先を読んだ差の大きい手を控えで残します)。`--opp-records` と併用でき、要約の見出しは使った役割 (`record`・`bench`・`record・bench`) になり、手数と局面数は両方の合計です。`--revive-bench`・`--demote-alts` の判定もこの伝播の値を使います (控えを伝播に使っても役割は変えず、alt に戻すのは `--revive-bench` の条件を満たした手だけ)。省略時の動きは変わりません。
- `--bridge-table` は、補わないで伝播したときと補ったときの main の値を局面ごとに比べ、補ったときに `--line` 以上悪くなった局面を、`--opp-freq` があれば重みの大きい順 (同じなら悪化量の大きい順、次に key の順)、無ければ悪化量の大きい順 (同じなら key の順) に書きます。列は `key ply side main plain bridged drop best best_value plain_black bridged_black weight` で、`plain`・`bridged`・`best_value` は手番の側から、`plain_black`・`bridged_black` は評価値、`best` は補ったときの 1 位の手です。補わない側の伝播も、補う側と同じく反転した局面へ辺を張らずに解くので、表の差は補ったことによる差だけです。

点検の表は、main が 1 位から線以上負ける局面 (`--switch-rule propagated` では 1 以上負ける全局面) を差の大きい順 (同じ差は key 順) に並べます。値は同値の -1 補正を戻した値で、同じ値なら通常は main を 1 位とみなします。合流手を含む循環の置換候補も表に含めます。列は `key ply side source main main_value main_from main_eval best best_value best_from best_eval gap main_value_black best_value_black` です。`*_value` は手番の側から見た伝播後の値、`*_from` は値の出どころ (`eval` = 直接の読み、`propagated` = 子局面からの伝播)、`*_eval` は元の読みの値 (無ければ空)、`source` は main の行の source、`*_value_black` は評価値 です。

標準出力に要約を出します: 局面数 (手番ごと)、手の数・値の分かる手の数・非合法手・除いた bench・record、読みの値から伝播で変わった手の数と差の分布、読みの値が無く伝播で値が付いた手の数、main・alt が 2 手以上の局面数、main が 1 位から線未満・線以上負ける局面数、main の値が分からない局面数、補った相手の手番の局面の数、循環 (自明でない強連結成分) の数。

### main を替える規則 (`--switch-rule`)

`--switch-rule line` (既定) は、main が 1 位から `--line` 以上負ける局面 (`--deep-plies` では両方の先が続く線未満の局面も) を表に出し、1 位の値が子局面からの伝播 (`best_from=propagated`) なら main を替えます。

`--switch-rule propagated` は線を使わず、値の出どころで決めます。main が 1 位から 1 でも負ける局面を全部表に出し、1 位の値が手の先の局面の値から来ていれば、main の値の出所によらず main を 1 位に替えます (同じ値なら main を残すのは `line` と同じです)。1 位の値が 1 段なら替えません。直接の読みが伝播した値より良く見えるときは過大なことがあり、木を根から読み直さないと比べられないので、`--single-enqueue-out` でその局面を根にして 直接の読みの手 (main も 1 段なら両方) を `game` に入れ、局面の手番の側を `own` にした木の行を出します。`--bridge-replies` で補った相手の手番の局面と `--opp-records` の record だけの局面では、残した着く手の読みの値が最善なら手の値は読みそのものなので、表の `*_from` も `eval` にして 直接の読みとして扱います (record の読みが最善なら先の局面の値です)。要約の置換の行に、1 位の値が 1 段なので替えなかった局面の数を出します。並びは `--opp-freq` があれば重みの大きい順 (`--min-weight` 未満は除く)、無ければ差の大きい順です。`--deep-plies` とは併用できません。 20 手目より前の局面の替わりは、続く `master hold-early` が元の main との比較で戻すので、audit では分けません。

`--walk-table` を渡すと、`--single-enqueue-out` の行の重みは `--opp-freq` の重みの代わりに辿りの重みになります (下限も `--min-weight` でなく `--single-min-weight`)。局面の辿りの重みは、walk の表の行のうち `side` が局面の手番の側と同じ行 (その局面で手を選ぶ側を自分とした辿り) について、`moves` の手順がその局面を通るか、その局面で止まる行の `weight` の和です。手順が同じ局面に戻る行でも 1 行で 1 回だけ数えます。相手の側を自分とした辿りがその局面を通る重みは数えません。walk の表は同じ手数・同じ局面への合流を最初の手順の行にまとめるので、合流の手前の局面の重みは、まとめられた手順の分だけ小さくなります。`master audit` の `--opp-freq`・`--opp-book` の重みは元データを辿り直して求めるので合流でも欠けません。walk の表は、版の辿りと同じ相手の手の選び方の重みをそのまま使いたいときと、`--opp-freq` を受けない `tree register` で使います。`moves` は初期局面からの手順として読みます (`master walk --start-moves` の表も開始手順を含みます)。複数の表の重みは足すので、同じ側の重なる表 (全体の walk と、その一部を辿り直した `--start-moves` の walk) を両方は渡しません。行は重みの大きい順 (同じ重みは差の大きい順、次に key の順) に並べ、memo に `weight=` を書きます。辿りが通らない局面は重み 0 です。`--single-min-weight` で除いた局面の数と残りの数を標準出力に出します。`--single-priority-band` は重みの帯ごとに priority を決めます。たとえば `--single-priority-band 0.05=1 --single-priority-band 0=7` は重み 0.05 以上を 1、ほかを 7 にします

### 反駁の点検

読みの MultiPV の 2 位以下の値は 1 位より甘く出やすく、伝播で 1 位の手の先が掘られて値が下がると、先を伸ばしていない甘い手が伝播後の 1 位に繰り上がります。`--refutation-table` か `--enqueue-out` を渡すと、次の局面を出します。どちらも渡さなければ、上の表・要約・`--out-db` の出力は変わりません。

- 伸ばした手 (`*_from` が `propagated`、book 内の子局面から値が来る手) と伸ばしていない手 (`eval`、直接の読み) の両方に値の分かる手がある局面で、伸ばしていない手の最善 `best` が伸ばした手の最善 `expanded_best` を `--refutation-margin` 以上上回る局面 (同じ値なら元データの順で先の手を最善とします)。
- 値は同値の -1 補正の前の値で比べます。伝播の書き出し (`--out-db` と `book_backprop`) は 1 位と同値で選ばなかった手を -1 するので、補正後の値で比べると同値の手が margin 1 で当たるためです。そのため反駁の表と点検の表の値は、`--out-db` の値と 1 違うことがあります。
- 伝播前の順位は深さの違う読みが混ざるので条件にしません。伝播前の読みの値に `best` の読みの値より大きい手があれば `swapped` を 1 にします (同値なら入れ替わっていないとみなします)。`main_is_best` は main が `best` なら 1 です。

反駁の表の列は `key ply side main main_value main_from best best_value best_eval expanded_best expanded_best_value expanded_best_eval margin swapped main_is_best weight best_value_black expanded_best_value_black source best_source` です。`margin = best_value - expanded_best_value`、値は手番の側から、`*_black` は評価値、`source` は main の行の source、`best_source` は `best` の行の source です。main の値が分からなければ `main_value`・`main_from` だけ空にします (`main` には手を書きます)。重み `weight` は `--opp-freq` を渡したときだけ埋まり、局面の手番の側を自分として `master rejoin` と同じ規則で初期局面から辿った重みです (main だけで辿るので、alt からしか届かない局面は 0)。重みがあれば重みの大きい順、無ければ `margin` の大きい順 (同じなら key 順) に並べ、`--min-weight` 未満の局面を除きます。

`--enqueue-out` は表の順で 1 局面 1 行、`book_mine tree enqueue --from` にそのまま渡せる行を書きます (書く前に enqueue と同じ検査を通します。キューには触りません)。

- `root` は `best` を指した後の局面 (相手の手番、手数は元データの `ply` + 1)、`own` は `best` を指す側 (`key` の手番、定跡の自分の側)、`depth` は `--refutation-depth` です。相手の手番の根では木が相手の応手を `opp_n` 手まで伸ばすので、`best` が相手の応手に耐えるかを読めます。
- `id` は `<key と best の SHA-256 の先頭 16 桁>_refut_<b|w>` です。同じ局面・同じ `best` を足し直すと同じ id (キューは同じ id の最後の行が有効)、`best` が変われば別の id になります。
- `priority` は `--priority + min(表の順位, 99)` です (表の順位は 0 始まりで、重みがあれば重みの順、無ければ `margin` の順)。小さいほど先です。
- `memo` は `refutation margin=<margin> best=<best> expanded_best=<expanded_best>` です。

標準出力の要約の後に、値の分かる手が 2 手以上の局面数、伸ばした手と伸ばしていない手の両方がある局面数、当たる局面数 (`swapped`・`main_is_best` の数)、`margin` の分布を出します。重みがあれば表の行数と重みの下限で除いた数、`--enqueue-out` があればキューの行数も出します。出力先が元データ・`--opp-freq`・他の出力先と同じファイルなら止まります。

注意:

- 点検の表は読み直しの候補です。木で伝播した値と 直接の読みを比べるので、深さの違う値が混ざります。main を自動では替えません。
- 相手の手も定跡の手だけで見るので、定跡の外の相手の手で同じ局面に戻る循環 (先手の千日手) と、定跡の外の相手の手で値の低い局面に合流する所は、この伝播では見つかりません。それぞれ `master cycles` と `master rejoin` で調べます。
- 元データは全件を読み、局面数と手の数に比例するメモリを使います。伝播用のグラフは一時 `.db` を介さずメモリ内で1回だけ構築します。key の検査・索引の作成には読み取り専用の軽い局面を使い、利きの全升集計・NNUE の駒表・駒割の計算を省きます。手を指す経路では完全な `Position` を使います。頂点の展開では詰めた局面から完全な局面を直接構築し、在庫検査とハッシュ計算を1回だけ行います。値の分からない手と、手が無くなる局面を同じ配列内で除き、消えた直接の子局面に残る反転局面があれば辺を張り替えます。`rejoin` / `cycles` / `borrow` の元データの値の伝播もこの経路を使います。

## `master rejoin`: 相手の手で定跡に戻ると値が下がる局面

**`master rejoin` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データの表 |
| `--table PATH` | 必須 | 一覧 (TSV) の出力先 |
| `--line CP` | `40` | 線。戻った先の値が手前で期待した値からこの値以上下がる所を出す（1 以上） |
| `--side b\|w\|both` | `both` | 自分の側 |
| `--preset default\|random` | `random` | 自分の手番で辿る手。`default` = main だけ、`random` = main と alt (書き出しのプリセットと同じ) |
| `--draw-value-black CP` | `-70` | 値の伝播に使う千日手の値 (`master audit` と同じ) |
| `--draw-value-white CP` | `70` | 値の伝播に使う千日手の値 (`master audit` と同じ) |
| `--direct-lookup` | off | 対局で定跡を直接のキーだけで引く前提で値を伝播し、反転キーで合流した局面で止めない (`master cycles` の「反転キーで合流した局面で止めない」) |
| `--direct-lookup-table PATH` | — | `--direct-lookup` で確かめなかった局面 (反転した向きの値を保たない・保証が破れる) の一覧 (TSV) の出力先（--direct-lookup が必要） |
| `--opp-records` | off | 相手の手番の読みの値のある record を audit と同じ規則で伝播に含め、定跡に無い手として数えない。自分の手番の指す手は増やさない |
| `--opp-bench` | off | 相手の手番の読みの値のある bench を audit と同じ規則で伝播に含め、定跡に無い手として数えない。自分の手番の指す手は増やさない |
| `--bridge-replies` | off | 元データに無い相手局面を audit と同じ規則で補い、着く手の読みの値を上限として残す |
| `--opp-freq PATH` | — | 相手の手の頻度の定跡。`book_from_csa --no-instant-filter --min-rating 3800 --max-ply 80` などで強い対局から作った `.db` (手の count を局数として使う)。渡すと重みを付ける |
| `--min-games N` | `3` | 重み: 相手の局数がこれ未満の局面と手では頻度で指さない (`--opp-book` が無ければそこで止める) |
| `--max-ply N` | `80` | 重み: 初期局面からこの手数まで辿る |
| `--weight-floor X` | `1e-5` | 重み: これ未満の重みの局面では辿るのを止める（0 以上） |
| `--min-weight X` | `0.0` | 一覧と局面の展開に使う重みの下限。下限未満の自分の手番の局面の先は辿らない (`--opp-freq` を渡したときだけ使う)（0 以上） |
| `--opp-book PATH` | — | 重み: 相手の手の大きい定跡 (`.db` か `.ybb`。`.db` は手数を除いた SFEN の順に並んでいること)。ファイルから引くので丸読みしない。`--opp-freq` が要る。手の選び方は `master walk --opp-book` と同じ (下の「調べ方」)（--opp-freq が必要） |
| `--opp-book-diff CP` | `30` | 大きい定跡で最善の値から許す差の上限（0 以上）（`--opp-book` が必要） |
| `--opp-book-best X` | `0.9` | 最善手全体の重み（0〜1）。同値の最善手で等分し、残りを差の上限内の他の手で等分する。最善手しかなければ全体で 1（`--opp-book` が必要） |
| `--opp-book-first` | off | 重み: 相手の手番では大きい定跡を先に引き、局面があればその手だけで指す（--opp-book が必要） |
| `--threads N` | `0` | スレッド数 (0 = 全コア)。結果はスレッド数によらない |

元データは逐次読み込み、`--opp-records`・`--opp-bench` の対象行も全列を保持せず、読みの値がある手の key・ply・move・平均評価値だけを伝播用に集約します。

```bash
book_mine master rejoin --master moves.tsv --table rejoin.tsv \
  --draw-value-black -70 --draw-value-white 70 [--direct-lookup [--direct-lookup-table flip.tsv]] [--line 40] [--side both] [--preset random] \
  [--opp-records] [--opp-bench] [--bridge-replies] \
  [--opp-freq strong_games.db --min-weight 0.001]
```

自分 (RAMU) が定跡の手を指した後、相手が定跡に無い合法手を指して別の定跡の局面に戻るとき、戻った先の値がその手前で期待した値より `--line` 以上下がる所を一覧にします。rejoin の比較元の伝播は相手の手も定跡の手だけで見るので、相手が定跡に無い手で合流すると手前の値が実際より高く見えます。一覧の「掘る局面」で相手の手を読み足すのが対処です。元データは書き換えません。

点検で `--opp-records --opp-bench --bridge-replies` を使う版は、rejoin にも同じ 3 つを渡してください。千日手の値も揃えます。これらを省略した既定の動作は main・alt だけの伝播です。いずれかを指定すると先後反転への辺を張らず、RAMU の側を固定して期待値と戻った先の値を同じグラフで求めます (`--direct-lookup` は併用できますが効果はなく、`--direct-lookup-table` は併用不可)。record だけの相手局面の上限も audit と共通です。相手の未収録の合法手で戻る組は引き続き全て調べます。audit と違い、rejoin は `--since` による指し手の降格 (不成の行を record にする処理) をしないので、降格される行がある元データでは `--opp-bench` で拾う手の集合が audit と少しずれます。`--bridge-replies` で補っただけの応手は元データの手にはならず、その組の値も比較します。

調べ方:

- 初期局面から、自分の手番では `--preset` の手、相手の手番では合法手 (不成を含む) のうち元データの局面に戻る手を辿ります (先後反転した局面は引きません。対局の `FlippedBook=false` と同じ)。辿れた自分の手番の局面 `key` で手 `move` を指した後の、相手の手番の局面を `dig` とします。`dig` で相手が伝播に入っている手 (値の分かる main・alt、指定時は record・bench も) 以外の合法手 `rejoin_move` を指して元データの局面 `rejoin` に戻る組を見ます。
- 手前で期待した値 `expected` は `move` の伝播後の値、戻った先の値 `rejoin_value` は `rejoin` の main の伝播後の値です。どちらも自分の側から見た値で、伝播は `master audit` と同じです。`expected - rejoin_value` (`drop`) が `--line` 以上の組を出します。値の分からない手は数だけ要約に出します。
- 重み `weight` は `key` に来る重みです。自分は main を指し、相手は `--opp-freq` の局面ごとの手の頻度で指すとして、初期局面から辿ります。
  `--opp-book` があれば、局数が `--min-games` 未満の局面は全部を、局数が足りる局面でも局数の少ない手に行く分を、大きい定跡の手 (`--opp-book-diff`・`--opp-book-best` の割り振り) で指します。
  `--opp-book-first` なら大きい定跡に手のある局面はその手だけで指します。大きい定跡の手は書かれたままの局面で引きます (先後反転では引きません)。同じ手数で同じ局面に来た重みは足し合わせ、局面の重みは手数をまたいで足します。そのため重みは確率ではなく、来る回数の期待値です。自分の手番で元データに無い局面、相手の局数が `--min-games` 未満の局面 (`--opp-book` があれば、大きい定跡にも手が無い局面)、`--weight-floor` 未満の重みで止めます。`--preset random` でも重みは main だけで辿るので、alt からしか届かない局面の重みは 0 になり、`--min-weight` を 0 より大きくすると一覧から落ちます。

`--opp-freq` と正の `--min-weight` を併用すると、自分の手番の局面の重みが下限未満なら、その局面の手の生成・展開を止めます。下限と等しい局面は展開します。一覧は `key` の重みで絞るので、相手の手番の局面は重みによらず展開します (alt の手の先の相手の局面は重みが 0 でも、`key` の重みが下限以上なら一覧に出ます)。これは一覧を最後に絞るだけの場合と結果が異なることがあります。重みを求める経路 (自分は main、相手は対局の頻度) と調査で辿る経路 (自分は preset、相手は元データに戻る全合法手) は異なるため、下限未満の自分の手番の局面の先に、別の経路の寄与で重みが下限以上になる局面があっても、調査の経路がそこを通らなければ一覧に出ません。下限を省く (既定 0) か `--opp-freq` を省くと、調査の全経路を辿ります。値の伝播・元データと頻度の定跡の読み込み・索引作成は絞りません。

一覧の列は `side key ply move role expected dig rejoin_move rejoin rejoin_main rejoin_value drop expected_black rejoin_value_black weight dig_games rejoin_games` です。`role` は `move` の役割 (`main` / `alt`)、`*_black` は評価値、`dig_games` は `dig` での相手の局数、`rejoin_games` はそのうち `rejoin_move` の局数です (重みの列は `--opp-freq` を渡したときだけ埋まります)。重みがあれば重みの大きい順、無ければ `drop` の大きい順に並べます。一覧の出力先が元データか `--opp-freq` と同じファイルなら止まります。標準出力には手番ごとに、辿れた自分の手番の局面の数、定跡に無い手で戻る組の数と掘る局面の数、値の分からない手の数、一覧の件数を出します。重みで展開を止めた局面があれば、その数も出します。重みの下限で一覧から除いた件数は、展開した範囲内だけの集計です。

範囲と計算量:

- 範囲は自分の定跡の手で初期局面から届く局面だけです。`--preset default` で狭く、`random` で広くなります。重みで絞るには `--opp-freq` と `--min-weight` を使います。
- 相手の手番の局面ごとに全合法手 (平均 80 前後) について、局面を進めずに行き先のハッシュ値を求め、元データの局面と一致した手だけ局面を進めて、32 バイトに詰めた局面で確かめます。根からの段ごとに局面を並べて展開し、先手と後手も並べて解きます。時間は辿れる相手の手番の局面の数 × 合法手の数と、`master audit` と同じ伝播に比例します。
- 元データと頻度の定跡は全件を読み、局面数に比例するメモリを使います (頻度の定跡は辿らない局面の分も読みます)。辿るグラフは局面を 32 バイトに詰めて持ち (玉の欠けた局面は SFEN で保持します)、key の文字列は出力のときだけ作ります。通常局面では、局面ごとに約 70 バイト、辺ごとに 12 バイトです。強い対局の頻度の定跡から作った 88 万局面の元データ (全局面が初期局面から届く) で、両方の手番・`random` で 4 スレッド約 35 秒・ピーク約 1.4 GB でした (別の計算が並走する 32 論理コアの機械)。

## `master cycles`: 先手の千日手の循環を塞ぐ手

**`master cycles` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データの表 |
| `--table PATH` | 必須 | 外す手の一覧 (TSV) の出力先 |
| `--side b\|w\|both` | `b` | 循環を塞ぐ側 |
| `--draw-value-black CP` | `-70` | 手の値の伝播に使う千日手の値 (`master audit` と同じ) |
| `--draw-value-white CP` | `70` | 手の値の伝播に使う千日手の値 (`master audit` と同じ) |
| `--direct-lookup` | off | 対局で定跡を直接のキーだけで引く前提で手の値を伝播し、反転キーで合流した局面で止めない (下の「反転キーで合流した局面で止めない」) |
| `--direct-lookup-table PATH` | — | `--direct-lookup` で確かめなかった局面 (反転した向きの値を保たない・保証が破れる) の一覧 (TSV) の出力先（--direct-lookup が必要） |
| `--apply` | off | 元データを書き換える。外す手を `record` に、main を外した局面の替わりの手を `main` にし、どちらの行も note の末尾に `--note` を付ける。塞げない循環が残るときは書き換えずにエラーで止まる (一覧と要約は出す) |
| `--removable-since TAG` | — | 外してよい手を、元データの `since` がこの値の行に限る (複数回指定可)。新しく登録した木の手だけで塞ぎ、前からある手 (丁寧な定跡・上位 AI の手など) を残したいときに使う。省くと全部の手を外してよい（繰り返し可） |
| `--note VALUE` | `千日手の循環を塞ぐため指さない手にした` | 書き換えるときに note に付ける文（タブ・改行不可） |
| `--entry-depth N` | `4` | `--removable-since` を渡したとき、外してよい手だけでは塞げない循環が残ると、その循環へ入る手を、外してよい手でなくても (curated の手を除く) 外してよくする範囲 (下の「循環へ入る手を外す」)。循環の局面から自分の手で数えて N 手前まで。0 なら外してよい手だけで塞ぐ |
| `--threads N` | `0` | スレッド数 (0 = 全コア)。結果はスレッド数によらない |

```bash
book_mine master cycles --master moves.tsv --table cycles.tsv \
  --draw-value-black -70 --draw-value-white 70 [--direct-lookup [--direct-lookup-table flip.tsv]] [--side b] [--removable-since 20261028-x18] \
  [--entry-depth 4] [--apply --note "計画の名前"]
```

自分の定跡の手と、相手の合法手で定跡に戻る手でできる循環 (千日手になり得る、同じ局面に戻る道) を見つけ、自分の手番の手だけを外して (指さない手 = `record` にして) 循環を無くす手の組を出します。後手の千日手は許しているので、既定は先手だけです。`--side w` / `both` で後手も出せます。既定は一覧と要約だけで、`--apply` を付けると元データを書き換えます。

反転キーで合流した局面で止めない (`--direct-lookup`):

手の値の伝播は、手の行き先の局面が元データに無く、先後反転した局面 (盤を 180 度回して先後を入れ替えた局面) があれば、その局面の値を反転した向き (手番を入れ替えた向き) で解いて使います。千日手の値が先後で違うと、同じ局面でも向きによって最善の手が変わることがあります。

- **既定の検査が守るもの**: 1 つの局面の行を、反転した局面でも引く定跡 (対局で、局面が定跡に無いとき先後反転した局面の項目を引く設定) の整合です。局面の値の一番高い行が反転した向きでもその向きの値を保つことと、反転した向きで指しても千日手・連続王手の循環で値が破れないことを確かめ、保てなければ「反転キーで合流した N 局面」のエラーで止まります。
- **`--direct-lookup` を付けると**: 対局で定跡を直接のキーだけで引く (反転した局面の項目を引かない) 前提で解きます。反転した局面への手の値は同じく反転した向きで解いた値を使いますが、その手を指した先は定跡の外とみて、上の 2 つで止めません。局面の手の値は保存されている向きの値です。
- **既定と変わり得る値**: 同値の手のうちどれを残してどれを -1 するかは、既定では反転した向きでも値を保つ手を優先して決めますが、`--direct-lookup` では保存されている向きの結果だけで決めます。保証検査で絞る局面も反転した向きを数えません。このため、同値の手の -1 の付き方が既定と違うことがあり、手の値の順で決める `master cycles` の外す手・替わりの main、`master rejoin` の一覧も変わり得ます。同値でない手の値は変わりません。
- **保証されなくなること**: 反転した局面の項目を引く設定でこの元データの定跡を使うと、反転した向きで引かれた行の手が、その向きの最善の手でなかったり、値の約束を破る循環に入ったりし得ます。反転した局面を引く運用では付けないでください。保存されている向きの保証 (直接の子局面だけでできる循環) は `--direct-lookup` でも確かめ、破れればエラーで止まります。
- **値の意味**: 反転した局面への手の値は「その先も両者が定跡の手の中で最善を指す」とみた見積もりです。直接のキーだけで引く対局では、その手の先は定跡の外なので、定跡の手で実現する値ではありません (定跡に無い手の読みの値と同じ扱いです)。

付けたときは、確かめずに済ませた局面を止めずに数え、標準エラーに 1 行で出します: 反転した局面へ着く手の数・その手を持つ局面の数・値の一番高い手がどれも反転した局面へ着く局面の数と、種類別の局面の数 (値の一番高い手のどれかが反転した向きではその向きの値を保たない局面 / 値の一番高い手を反転した向きで指すと千日手・連続王手の循環で値の約束が破れる局面)。`--direct-lookup-table <PATH>` を付けると、その局面の一覧を TSV に書きます。列は `kind` (`value` = 値を保たない、`guarantee` = 保証が破れる)・`key`・`stored` (保存されている向きの値)・`flipped` (反転した向きの値)。値はその向きの手番の側からで、`guarantee` の行は値の列が空です。種類ごとに key 順で、両方に当たる局面は 2 行になります。既定の検査は最初に見つけた局面で止まるので、エラーに出る数とは一致しないことがあります。

`tree register --auto-skip-flip` は既定の検査 (反転した向きも保つこと) で止まる局面を登録から除く機能です。`--direct-lookup` は別のコマンドの指定なので同時に使ってもエラーにはなりませんが、`--direct-lookup` で解くなら除く必要は無く、除いた局面の木の読みが登録されなくなるだけです。直接のキーだけで引く運用では `--auto-skip-flip`・`--skip-keys` を付けずに登録してください。

グラフと循環:

- 初期局面から、自分の手番では main と alt、相手の手番では合法手のうち元データの局面に戻る手を辿ります (`master rejoin` と同じグラフ、先後反転なし)。初期局面から届く自明でない強連結成分 (局面 2 つ以上) を循環として数えます。main と alt の全部で塞ぐので、main だけで指すとき (書き出しの default プリセット) の循環も無くなります。

外す手の選び方:

外す候補を次の 3 通りで作り、それぞれ下の「戻す」「main を替える」を通して、根から届く循環に残る局面の少ない方、同じなら外す手の少ない方、外す main の少ない方 (同じなら A、B、C の順) を採ります。どれを採ったかを要約に出します。`--removable-since` を渡すと、どの外し方も外してよい手だけを外します (外せない手だけでできた循環は、手前の入口も外してよい手で切れないときに塞げない循環として残ります)。

- **A (循環ごと)**: 循環ごとに、その中の自分の手のうち外せる手 (その局面に 2 手以上残る手) を外します。小さい循環では、外した後に循環に残る局面の数の一番少ない手を 1 手ずつ選びます。大きい循環 (元の循環ごとの、候補の手の数 × 循環の中の辺の数の累計が 2,000 万を超えた循環) では、残したい手から先に辿る深さ優先探索で、循環を閉じるたびにその循環の中の手を外します。どちらも同じ条件なら alt を main より先に、値の低い手 (値の分からない手が先) を先に外します。外す手が少なくなりやすい反面、自分の手が 1 手ずつの局面だけでできた循環の手前 (入口) は切らないので、塞げる循環が残ることがあります。
- **B (抜けるまでの段数)**: 定跡を抜ける局面 (行き先の無い局面) から逆に辿り、定跡を抜けられる局面と、抜けるまでの段数を求めます (ゲームのアトラクタ)。自分の手番の局面は抜けられる局面へ行く手が 1 つあれば、相手の手番の局面は全部の手が抜けられる局面へ行くなら抜けられます。`--removable-since` で外せない手のある自分の手番の局面は、その手が必ず残るので、外せない手の行き先が全部抜けられる局面のときだけ抜けられます。抜けられる自分の手番の局面で、抜けられない局面へ行く手と、同じ循環の中で段数の減らない局面へ行く手を外します。根が抜けられる局面なら、各局面に 1 手ずつ残して循環を無くす組がある限り、必ず塞げます。
- **C (最小)**: 循環 (元の強連結成分) ごとに、循環を全部無くし、各局面に手を 1 つ以上残す組のうち、外す手の数が一番少ない組 (同じなら外す main の少ない組) を整数計画で求めます。変数は循環の中の局面へ行く外せる手で、循環ごとに「その循環の外せる手を 1 つ以上外す」制約を、解いた組で残る循環を見つけるたびに足して解き直します (足すのは見つけた循環の最短の道。残る循環が無くなった解がそのまま最小です)。手前の入口を切って根から届かなくする組は考えません (それは B が扱います)。循環の中の外せる手だけでは塞げない循環 (手が 1 手ずつの局面だけでできた循環など) と、上限 (外せる手が 1,000 を超える、足した制約が 2,000 を超える、解き直しの全部で分枝 1 万、解き直し 200 回、解き直しの前の時点でピボットの合計が 30 万以上 (1 回の解く途中では止めない)) に当たった循環は A の組を使います。上限は 1 つの循環の整数計画のメモリ (未探索の分枝ごとに変数と制約の数に比例する) と時間 (解き直すたびに制約が増えて重くなる。乱数で作った密な循環 (変数 188〜811) で上限に当たるまで 6〜13 秒の実測。最大の時間の保証ではありません) を抑えるためです。上限は時間でなく回数なので、結果は機械によりません。要約に、循環ごとの結果 (解けた / 循環の中では塞げない / 上限) の数を出します。

その後の処理 (A・B・C 共通):

- **戻す**: 外した手を main・値の高い順 (値の分からない手は後) に 1 手ずつ戻し、戻しても初期局面から届く循環ができない手は戻したままにします。
- **main を替える**: main を外した局面は残る手のうち値の一番高い手 (合法な手を先に、同じなら元データの順) を main にします。curated の手が残っている局面では curated の手から選びます (curated の行だけで書き出す定跡にも main が 1 つ要るため)。`--apply` は、書き換えた元データが `tree register` と同じ検査 (局面ごとに main がちょうど 1 つ、curated の行だけでも 1 つ) を通るときだけ書きます。

根から、自分がどの手を残しても相手が循環に持ち込める (B で根が抜けられない) ときは、循環が残ります。要約に「塞げない循環」として局面の列を出し、`--apply` でも元データを書き換えずにエラーで止まります。

循環へ入る手を外す (`--entry-depth`):

- 局面は元データから消しません。読まない経路の局面も DB としての値があり、後の読みで変わり得るためです。循環を塞ぐのは手を `record` (指さない手、DB では -30000) にすることだけで行い、循環の中の局面とその行は残します (record にした手も行は残ります)。
- `--removable-since` の手だけでは根から届く循環が残るとき (循環の中の自分の手番の局面が、この版で入った 1 手だけの局面などのとき)、その循環へ入る手を外してよい手に足して解き直します。候補は、B で抜けられない自分の手番の局面 (手が 2 つ以上) の手のうち、抜けられない局面へ行く手で、curated の手を除きます。手が 1 つの局面の手は、外してよくしても抜けられるかが変わらないので候補にしません。候補の段数は、手の行き先から抜けられない循環の局面まで自分の手を何手指して着くか + 1 です (相手の手は数えません)。循環の局面へ相手の手で入る局面の手 (循環の局面の親の局面の手) と、循環の中の手が 1 段、その手前の局面の手が 2 段です。
- 段数 1 から `--entry-depth` まで、その段数までの候補を全部外してよくして B で初期局面が抜けられる最初の段数を探します。手が 1 つしか無い局面はその手を外せないので抜けられないままで、そこへ入る手 (1 段上の手) が次の段の候補になります (上へたどる)。見つかった段数で、候補を全部外してよくしても抜けられない局面の手を除き、残りを残したい順 (段数の深い順、main、値の高い順 (値の分からない手は後)、元データの順) に 1 つずつ外してよい手から戻し、戻すと初期局面が抜けられなくなる手だけを外してよいままにします (どの 1 つを戻しても塞げない組で、最小とは限りません)。外してよくした手を実際に外すかと、main の替えは、上の外し方 (A・B・C、戻す、main を替える) がそのまま決めます。親の局面の main を外すと、残る手のうち値の一番高い手を main にするので、「各局面に main はちょうど 1 つ」は保たれます。
- `--entry-depth` の段数まで外してよくしても塞げなければ、要約に「循環へ入る手を --entry-depth の段数まで外してよくしても塞げない」と「塞げない循環」を出し、`--apply` でも元データを書き換えずにエラーで止まります。段数を増やすか、木の登録 (`tree register --skip-keys`) で循環に効く局面を外してください。
- 外した入る手は、一覧の `entry_depth` 列にその段数が入ります。要約に段数の上限と、外してよくした手の数・そのうち外す手の数 (main) を出します。
- `tree register` は `record` の手を登録し直さないので、次の版で同じ木を登録しても、record にした手がまた指す手に戻ることはありません (別の手や別の木の手が新しい循環を作ることはあり得るので、版ごとに `master cycles` を流します)。

局面ごと消す `--drop-new-positions <PATH>` はありません (指定すると未知のオプションのエラーで止まります)。`--removable-since <TAG> --drop-new-positions dropped.txt --apply` と呼んでいた所は `--drop-new-positions dropped.txt` を外して呼べば、既定の `--entry-depth 4` で入る手を record にして塞ぎます。消した key のファイルはできないので、`skip_keys` への追記も要りません。

一覧の列は `side key ply move role value eval new_main new_main_value entry_depth` です。`role` は外す手の役割、`value` は伝播後の値、`eval` は元データの読みの値、`new_main` / `new_main_value` は main を外した局面の替わりの main とその値、`entry_depth` は循環へ入る手として外したときの段数 (外してよい手なら空) です。標準出力には手番ごとに、外す前の循環の数と局面数 (default・random)、外す手の数 (main / alt)・main を替える局面の数・採った外し方、外した後の循環の数を出します。外した後の数は、同じグラフで外した手を除き main を替えて数え直した値です (自分の手番の辺を減らすだけなので、外した後の元データでグラフを作り直して数えるのと同じです)。一覧の出力先が元データと同じファイルなら止まります。

計算量: グラフは `master rejoin` と同じで、手番ごとに 1 回作り、先手と後手は並べて解きます。B と戻す段の準備は、グラフの大きさに比例します。A は 1 手 (大きい循環では 1 回の探索) ごとにその循環の中だけを分解し直し、厳密な採点の量は元の循環ごとに累計で上限を設けます。深さ優先探索は循環を閉じる辺ごとに探索の経路をなぞるので、長い経路に循環を閉じる辺が多いと循環の大きさの 2 乗程度になり得ます。戻す段は 1 手ごとに、その手の元の循環の中と、新しく根から届く局面を辿ります (戻せた手で届いた局面は以後辿り直しません)。A と C は循環ごとに並べて解きます。C の 1 回の整数計画は、循環の中の外せる手の数の変数と、局面ごとの制約、足した循環の制約でできます。上の 88 万局面の元データ (循環が先手 1,278・後手 1,803) で、両方の手番で 4 スレッド約 20 秒・ピーク約 0.9 GB でした (C を足す前と同じ。同じ機械)。循環へ入る手を外すときは、段数ごとに B の判定を 1 回 (グラフの大きさに比例) し、戻す候補はまとめて試して戻せない範囲だけを半分に分けて判定し (最悪で候補の数の約 2 倍の回数)、外してよい手を足して外し方を 1 回やり直します (元データは読み直しません)。約 21 万行の元データで外してよい手だけでは塞げなかった例 (1 段で塞げた) では、先手だけで入る手を外して解き直しまで約 6 秒・約 0.4 GB でした。元データの行 (書き換え用) は `--apply` のときだけ読みます。

## `master walk`: 自分が読み始める局面と重み

**`master walk` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データの表 |
| `--table PATH` | 必須 | 一覧 (TSV) の出力先 |
| `--side b\|w\|both` | `both` | 自分の側 |
| `--own-alts` | off | 自分の手番で main と alt を辿り、alt の先も木の根の候補にできる。bench・record は指さない |
| `--own-main-share X` | `0.5` | 自分の手番で main に配る重みの割合 (0 より大きく 1 以下)。残りは指せる alt で等分し、指せる alt がなければ main に全て配る。`--own-alts` が要る（--own-alts が必要） |
| `--opp-freq PATH` | — | 相手の手の頻度の定跡。手の count を局数として使うテキスト `.db` (`book_from_csa --no-instant-filter --min-rating 3800 --max-ply 80` など)。`--opp-book` と同じくファイルから引くので、`sfen` 行が手数を除いた SFEN の順に並んでいること (`book_from_csa` の出力はこの順)。`.ybb` は count を持たないので止まる |
| `--min-games N` | `3` | 頻度で指すのは局数がこれ以上の局面で、局数がこれ以上の手だけ |
| `--max-ply N` | `80` | 初期局面からこの手数で辿るのを止める (`max`) |
| `--weight-floor X` | `1e-5` | これ未満の重みの局面で辿るのを止める (`tiny`)（0 以上） |
| `--min-weight X` | `0.0` | 要約で数える局面とキューの行に書く局面の重みの下限 (同じ局面に別の手数で来た重みは足す)（0 以上） |
| `--opp-book PATH` | — | 相手の手の大きい定跡 (`.db` か `.ybb`。`.db` は `borrow cut` と同じく手数を除いた SFEN の順に並んでいること)。ファイルから引くので丸読みしない |
| `--opp-book-diff CP` | `30` | 大きい定跡で指すとき、最善の値からこの差以内の手を指す（0 以上） |
| `--opp-book-best X` | `0.9` | 大きい定跡で指すとき、最善 (同じ値の手は等分) の重み。残りを差以内の他の手で等分する (差以内の手が最善だけなら最善に 1)（0〜1） |
| `--opp-book-first` | off | 相手の手番では `--opp-book` を先に引き、局面があればその手だけで指す。定跡に無い局面だけ `--opp-freq` の頻度で指す。相手が自分の定跡を持つときに、その定跡を外れた後に手順の入れ替わりで定跡に戻る線も辿るため。`--opp-book` が要る（--opp-book が必要） |
| `--cont-max N` | `100` | 大きい定跡の最善を両者が指し続けた手順を辿る手数の上限 |
| `--enqueue-out PATH` | — | 自分が読み始める局面のうち重みが `--min-weight` 以上のものを、`tree enqueue --from` の行 (JSON Lines) に書く |
| `--max-root-ply N` | — | キューに書く根の手数 (SFEN の手数、一覧の `ply + 1`) の上限。同じ局面に別の手数で来た行をまとめた後の最小値で判定。`--enqueue-out` が要る（--enqueue-out が必要） |
| `--exclude-queue PATH` | — | 既存のキュー (JSON Lines) の木と同じ局面・同じ自分の側の根を除く (木の根と、`game` の最初の `depth+1` 手で通る局面)。繰り返して複数。`--enqueue-out` が要る（--enqueue-out が必要、繰り返し可） |
| `--opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--rounds N` | — | 読み直しの回数（0〜10）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--depth N` | `6` | キューに出力する木の段数（0〜20） |
| `--priority N` | `300` | キューの優先度の基準。順位（0 始まり、最大 99）を足して 1000000 を超えるとエラー。100 行以上出力する場合は基準を 999901 以下にする |
| `--tag VALUE` | `walk` | id `<tag>_<根の手数>_<局面の hash 16 桁>_<b\|w>` の接頭辞（`[A-Za-z0-9_-]` の 1〜40 文字） |
| `--game-from-book` | off | キューの行の `game` に、大きい定跡の最善を両者が指し続けた手順の最初の `depth+1` 手を入れる (木がその手を読みの順位によらず伸ばす)。`--opp-book` が要る（--opp-book が必要） |
| `--start-moves USI` | — | 初期局面からこの手順 (空白区切り) を指した局面から、重み 1 で辿り始める。手は元データや定跡に無くてもよい。合法でない手があるか、手数が `--max-ply` を超えるとエラーで終わる。main 以外の作戦 (初手の alt など) の側で読み始める局面を出すのに使う。別の手順の結果を同じキューに積むなら `--tag` を分ける (同じ局面・同じ根の手数は同じ id になる) |
| `--opp-records PATH` | — | 強い対局の 1 局 1 行の JSON Lines (`.gz` 可)。止まりの局面とその 10・20 手前に着いた局数・得点・勝敗の列を一覧の末尾に足す |
| `--records-min-rate X` | `3800.0` | 集計する対局の両者に適用するレートの下限（有限値）（`--opp-records` が必要） |
| `--records-max-ply N` | `130` | 1 局あたりに調べる手数の上限（`--opp-records` が必要） |

```bash
book_mine master walk --master moves.tsv --table walk.tsv \
  [--opp-freq strong_games.db] [--opp-book big.ybb --opp-book-diff 30 --opp-book-best 0.9 [--opp-book-first]] \
  [--min-weight 0.005 --enqueue-out queue.jsonl --depth 6 --priority 300 --tag x19 --game-from-book] \
  [--start-moves "2g2f"]
```

既定では自分 (RAMU) は元データの main を指し、相手は強い対局の手の頻度か大きい定跡の手で指すとして初期局面から辿り、止まった局面とそこに来る重みを一覧にします。自分の手番で元データに行の無い局面 (自分が定跡を出て読み始める局面) が、木の根の候補です。大きい定跡を渡すと、その局面から大きい定跡の最善を両者が指し続けた手順の長さと終わりの値も出すので、相手が定跡でどこまで進めてくるかが分かります。元データは書き換えません。

辿り方:

- 自分の手番では既定で元データの main を指します (対局の default プリセットと同じ)。行が無ければ `own` で止めます。
- `--start-moves` を渡すと、その手順を指した局面から同じ規則で辿ります (その局面が元データに無く自分の手番なら、そこが `own`)。一覧の `ply`・`moves` とキューの行の根の手数・`memo` の手順は、初期局面からの手数・手順 (`--start-moves` を前に含む) です。
- 相手の手番では、`--opp-freq` の局数が `--min-games` 以上の局面なら、局数が `--min-games` 以上の手を局数の割合で指します。局数の少ない手に行った分と、局数の足りない局面は、`--opp-book` があればその手で指します (同じ手は重みを足します)。局数が足りず大きい定跡にも無ければ `out`、局数の少ない手のうち大きい定跡で埋まらなかった分 (局数が足りていて全部の手が少ない局面を含みます) と指せない手の分は `rare` で止めます。重みが 0 になる手 (`--opp-book-best` が 0 か 1 のとき) は辿りません。`--opp-book-first` では順が逆で、大きい定跡に手のある局面はその手だけで指し、無い局面だけ上の頻度の規則で指します (頻度で指した後の局数の少ない手の分は、大きい定跡にも無いので `rare`)。大きい定跡に手はあるがどれも指せない局面は、頻度に戻らずその分を `rare` にします。
- 重みが `--weight-floor` 未満なら `tiny`、`--max-ply` 手に達したら `max` で止めます。同じ手数で同じ局面に来た重みは足し合わせ、手順は最初に辿ったものを残します。止まった重みの合計は手番ごとに 1 です。
- 大きい定跡の手は書かれたままの局面で引きます (先後反転では引きません)。自分が main のみを指し、相手の手に `--opp-freq` だけを使うときは `master rejoin` の重みと同じ辿り方で、相手の局数が足りずに止まった分が `out` と `rare` に出ます。

一覧の列は `side stop ply weight games book_moves cont_plies cont_end_black key moves cont entry_move entry_value_black entry_value_kind entry_source` です。`ply` は初期局面からの手数、`games` は `--opp-freq` のその局面の局数、`book_moves` は大きい定跡のその局面の手の数、`cont` は `own` の局面から大きい定跡の最善を両者が指し続けた手順 (局面が繰り返すか、定跡に無くなるか、定跡の手が指せないか、`--cont-max` 手で止めます)、`cont_plies` はその手数、`cont_end_black` は最後に引けた局面の最善の値を評価値 です。`entry_move` は止まった局面に入った最後の手 (USI)、`entry_value_black` は元データのその手の `evals` の先頭を評価値に直したもの、`entry_value_kind` と `entry_source` はその行の `value_kind` と `source` です。どの止まり方にも付け、手が元データに無ければ値・由来・source は空、`evals` が空なら値は空、根で止まって手順が空なら 4 列とも空です。
`--opp-records <PATH>` (強い対局の 1 局 1 行の JSON Lines、拡張子 `.gz` なら gzip。各行は `br`・`wr` (両者のレート)・`res` (`b`・`w`・`d`)・`mv` (手ごとの配列で先頭が USI の手) を持つ) を渡すと、
列 `n0 score0 n10 score10 n20 score20 median_len_after black_wins0 white_wins0 draws0` を末尾に足します。
止まりの局面 (0)・その 10 手前・20 手前の局面のそれぞれについて、着いた対局の数 n と、行の side から見た得点 (勝ち 1・引き分け 0.5) の平均 score (小数 2 桁、0 局なら空) です。
10・20 手前の局面は、一覧の `moves` に載る代表手順上の局面です。手順が足りず手前の局面が無ければ 0 局です。median_len_after は止まりの局面から終局までの手数の中央値 (偶数個なら大きい方)、black_wins0・white_wins0・draws0 は止まりの局面に着いた対局の勝敗の内訳です。
数えるのは両者のレートが `--records-min-rate` (既定 3800) 以上で `res` が `b`・`w`・`d` の対局で、平手から `--records-max-ply` (既定 130) 手までの局面を局面で照らします (手順違いの合流も数え、1 局で同じ行・同じ手前の局面は 1 回)。
棋譜の途中に指せない手があれば、その対局はそこまでの局面だけを数えます。棋譜は 1 行ずつ読み、行の局面だけを覚えます。既存の 15 列の順と意味は変わりません (`--opp-records` の列はその後ろに足します)。手番ごとに重みの大きい順に並べます。標準出力には手番ごとに、止まり方ごとの重み、読み始める重みの手数の帯ごとの合計、読み始める局面の数 (同じ局面に別の手数で来たものは 1 つ) を出します。

キューの行は、同じ局面に別の手数で来た `own` の行の重みを足して 1 行にし (根の手数は最も小さい手数、`memo` の手順はその手数の手順)、重みの大きい順に priority を付けます。キューは同じ id で根の手数が変わる行を受け付けないので、id は局面と根の手数で決めます。同じ `--tag` で作り直すと、重みが入れ替わっても同じ局面・同じ根の手数は同じ id になります。出力先が入力のどれかと同じか、`--enqueue-out` と `--table` が同じファイルなら (別の書き方のパスでも) 止まります。

`--max-root-ply` と `--exclude-queue` はキューの行だけに適用し、一覧と読み始める局面・重みの要約は変えません。例えば根の手数が 30 未満のものだけを積むには `--max-root-ply 29` を渡します。priority の順位は条件で絞った後に付けます。`opts` は指定した項目だけを書き、全て省けば `opts` 自体を書きません。

`--exclude-queue` は `tree enqueue --from` の入力や serve の `<state>/targets.jsonl` を読めます。指定したファイルの順、各ファイルの行順に読みます。同じ id は serve と同じく最初の行の `root` (局面と手数) と `own` に固定し、それと違う行 (serve が拒否する行) は飛ばします。有効な行の `game` は最初に現れた順で重複なく合わせ、段数・`roots` などそれ以外の欄は最後の有効な行の値を使います (同じ id の前の行で足した手順も除外の対象に入る)。全行を enqueue と同じ関数で検査し、不正な行があれば (後の行で上書きされるものや、使う範囲より先の `game` の手も) エラーで止まります。段数が 1 以上の行について、`root`・`roots` と自分の側の組、および `root` から各 `game` の最初の `depth+1` 手を指して通る自分の手番の局面と側の組を除外対象にします。手数は一致条件に含めず、`own=bw` は両方の側を対象にします。段数 0 の行は除外対象にしません。serve の `targets.jsonl` には serve が拒否した行も残りますが、根と `own` を変えた行は上の規則で飛ばします。それ以外の理由で拒否された行があるキューでは `targets.status.json` の `rejected` を先に確かめてください。改行で終わらない書きかけの行があると、検査で止まります。標準出力には既存の木で除いた行数を側ごとに出し、既存 id ごとの件数も出します。複数の id に一致した行は側ごとの合計では 1 行、id ごとの件数では各 id に数えます。

辿る局面の数は手の分岐と重みの下限で決まり、候補手ごとに局面を進めます。頻度の定跡と大きい定跡は、辿った局面ごとに 1 回だけファイルから引き、丸読みしません。メモリは元データと辿った局面の数、および除外キューの id ごとの有効な定義 (同じ id の有効な行の別々の `game` の手順を合わせた分を含む) と除外対象の局面・側・id の組数で決まり、定跡ファイルの大きさによりません。除外キューを使わない場合は、約 7,800 局面の元データ、強い対局 (1 年分) から作った 88 万局面の頻度の定跡、1,900 万局面の `.ybb` で、両方の手番 1 スレッド約 2 秒・ピーク約 45 MB でした。

## `master exits`: 元データを辿って出口を列挙する

**`master exits` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 定跡の元データ (13 列 TSV) |
| `--schema PATH` | — | 語彙・読み条件の表。指定時は既存の master の道具と同じ検査を行う |
| `--table PATH` | 必須 | 出口一覧 (TSV) の出力先 |
| `--side b\|w` | 必須 | RAMU の側 |
| `--max-ply N` | `200` | 初期局面からの手数の上限。上限ちょうどの出口も出すが、そこから先は辿らない。上限で止まっただけの局面は出口にしない |
| `--start-moves USI` | — | 初期局面から空白区切りの手順を指した局面から開始する。手は元データに無くてもよい。手数はこの手順を含み、不合法な手や上限を超える手順はエラー |
| `--target-black CP` | — | RAMU が先手なら、入口の評価値がこれ未満の出口を `short` にする |
| `--target-white CP` | — | RAMU が後手なら、入口の評価値がこれ以上の出口を `short` にする |
| `--shallow-ply N` | `20` | `novalue-shallow`・`weak-shallow` にする手数の上限 (この手数を含む) |
| `--enqueue-out PATH` | — | 選んだ出口を `tree enqueue --from` の JSON Lines に書く |
| `--enqueue-class VALUE` | `short,novalue-shallow,weak-shallow` | キューにする class をカンマ区切りで指定。重複不可。`other` も指定でき、指定順を優先する |
| `--priority N` | `10` | キューの priority の始まり。絞り込み後の順位を 0 から 1 ずつ足す。1000000 を超えるとエラー |
| `--tag VALUE` | `exits` | id `<tag>_<根の手数>_<局面の hash 16 桁>_<b\|w>` の名前 (`[A-Za-z0-9_-]` の 1〜40 文字) |
| `--depth N` | `6` | キューの行の段数 (0〜20) |
| `--opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--rounds N` | — | 読み直しの回数（0〜10）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--exclude-queue PATH` | — | 既存キューを受付順に読み、id ごとの最後の行を使う。根と own が同じ木を照合する。一覧だけ出す場合も使える（繰り返し可） |
| `--exclude-min-depth N` | `6` | 照合する木の段数の下限。この段数未満の行は hold の照合にも使わない |
| `--skip-covered-hold` | off | `covered_hold` が空でない出口もキューから除く |

```bash
book_mine master exits --master moves.tsv --side b --table exits.tsv \
  --target-black 100 --enqueue-out exits.jsonl --exclude-queue targets.jsonl
book_mine tree enqueue --state tree-state --from exits.jsonl
```

自分 (RAMU) は main だけ、相手は main・alt の全ての手を指すとして幅優先で辿り、main・alt の行が無い局面を出口として 1 局面 1 行にまとめます。record・bench は指しません。それらの行だけがある局面も出口です。元データは書き換えません。

探索の各層と到達済みのキーは一時ファイルに置きます。各層で次の層の候補を局面キー・発見順で外部ソートし、同じキーの最初の入口を残します。到達済みの全キーを整列したファイルと逐次マージして、新しいキーだけを次の層にし、到達済みのファイルも置き換えます。次の層は発見順に外部ソートしてから展開します。到達済みとの照合は 1 層につき到達済みキー数と候補数に比例する逐次 I/O で、候補ごとの鎖の走査は行いません。出口と全ての入口、およびキューの候補は外部ソートし、表は局面キー順、キューは class の指定順 → 最短手数 → 局面キー順に逐次書き込みます。出力先と同じディレクトリの一時ファイルから rename して置き換えます。

探索と整列のメモリは元データ全体・到達局面数・出口数・入口総数には比例しません。元データの固定数の索引先頭位置、ソートごとに最大 1 MiB または 2,048 行の塊 (先に達した方。文字列・配列の管理領域と最大 1 行分を別途使用)、固定数のマージ用バッファ、および 1 局面分の元データ行を保持します。同じ出口への入口も全件をメモリに集めません。一時ディスクの使用量は元データと辿った局面・辺・出力の量に比例し、一時ファイルの置き場は OS の設定 (`TMPDIR` など) に従います。`--exclude-queue` は例外で、id ごとの最終行と照合する根の集合をメモリに保持するため、受付行とそこに含まれる根の量に比例しますが、元データの大きさには比例しません。

同じ局面 (手数を除いた SFEN) は最初に到達したときだけ展開します。一覧の手数と代表の入口は最短の経路のもので、同じ手数の経路が複数あれば幅優先で最初に見つけた入口 (親の局面に着いた順、同じ親では元データの行順) を使います。後から同じ出口に入る手も `entries` に集めます。先後反転では照合しません。自分の手番に alt だけがある局面では指す手がないため止まりますが、出口には数えません。

class は次の上から最初に当たるものです。

| class | 条件 |
|---|---|
| `short` | 自分の側の目標を指定していて、入口の値が目標に届かない (先手は `< target-black`、後手は `>= target-white`) |
| `novalue-shallow` | 入口の値が無く、`ply <= shallow-ply` |
| `weak-shallow` | `ply <= shallow-ply` で、入口の value_kind が `single`・`unknown`・空・`mean:` で始まるもの・`tree:N` の N が 6 未満 |
| `other` | 上のいずれにも当たらない |

一覧の列:

| 列 | 内容 |
|---|---|
| `side` | RAMU の側 (`b` / `w`) |
| `ply` | 初期局面から出口までの最短の手数 (開始手順を含む) |
| `key` | 出口の手数を除いた SFEN |
| `entry_key` | 代表の入口の、入る直前の局面 (手数を除いた SFEN) |
| `entry_move` | 代表の入口の手 (USI) |
| `entry_value_black` | 入る手の行の evals の平均を評価値に換算したもの。既存の平均計算と同じく整数に丸め、ちょうど半分なら偶数側へ丸める。入る手を指した側が後手なら符号を反転する。値が無ければ空 |
| `entry_value_kind` / `entry_source` | 入る手の行の value_kind / source |
| `entries` | 辿った全ての入口の `move:value_black` をカンマ区切り。同じ entry_key と move は 1 つにまとめ、entry_key → move 順。値が無ければ `move:` |
| `class` | 上の分類 |
| `covered_by` | 段数の下限以上で hold でない木の id (複数なら id 順のカンマ区切り) |
| `covered_hold` | 段数の下限以上で同じ根・同じ own の木があり、全て hold のときの id (同じくカンマ区切り)。`covered_by` は空のまま |

開始局面自体が出口で入口が無ければ、入口の欄は空です。`--start-moves` の最後の手が元データにある場合はその行を入口に使い、無ければ entry_key・entry_move だけを記し、値・種類・source は空にします。

既存キューの全行を enqueue と同じ関数で検査してから使います。同じ id の行はファイル内・ファイル間を通して最後の行で置き換えます。`root` と `roots` の局面と `own` で照合し、手数は照合に使いません。`own=bw` は両側に当たります。`game` の途中の局面は除外に使いません。hold だけの木は既定では再度読む対象に残します。

キューは `--enqueue-class` の指定順 → ply の浅い順 → key 順に並べ、`covered_by` が空の出口だけを書きます。根の手数は `ply + 1`、own は `--side` です。memo に class・entry_value_black・entry_value_kind・entry_move を書きます。標準出力には側ごとの辿った局面数、出口数、class ごとの数、除外数、hold の出口数、キューの行数を出します。`--skip-covered-hold` を指定した場合は hold の出口も除外数に含めます。

出力はそれぞれ原子的に書きます。出力先が master・schema・除外キューの入力と同じ場合や、一覧とキューの出力先が同じ場合はエラーで止まります。元データは既存のディスク索引で必要な局面の行だけを読み、丸読みしません。到達済みの局面キー、各層の展開待ちの局面と入口、出口と全ての入口、およびキュー候補は一時ファイルに置きます。メモリに入力件数に応じて残るのは、除外キューの id ごとの最後の定義と、根・own から id へ照合する集合で、受付行とそこに含まれる根の量に比例します。それ以外の作業メモリは固定上限のソート・マージ用バッファ、元データの固定数の索引先頭位置、および 1 局面分の元データ行です。

## `master game-gaps`: 対局の手順と元データの抜け

**`master game-gaps` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 13 列の元データ |
| `--line` | off | 元データの抜けによらず、実戦の線に両側の根を置く。出口判定は使わない |
| `--line-sides both\|loser\|winner` | `both` | `--line` で対象にする側 |
| `--collapse-cp CP` | `150` | `--line` の負けた側の崩れの閾値。正の値 |
| `--after-collapse N` | `3` | `--line` で崩れから追加する手数 (先後を合わせた手数) |
| `--schema PATH` | — | 他の master コマンドと同じ語彙・読み条件の検査 |
| `--games PATH` | 必須 | csa_client の JSON Lines、tournament の pair JSON Lines、CSA。内容で判別（繰り返し可） |
| `--player VALUE` | — | 自分の対局者名の空でない部分文字列。片側だけへの一致が必要。`--line` では省略可、指定しても無視（通常モードで必須） |
| `--until exit\|all` | `exit` | 自分が定跡を出る手の手前まで、または最後まで照合 |
| `--max-ply N` | — | 照合する手数の上限 (N 手目を含む) |
| `--skip-plies N` | `0` | N 手目以下を抜けの表と受付の根から除外 |
| `--exit-secs N` | `2` | CSA で、自分の読み筋つきコメントが無い局だけに使う出口判定の秒数 |
| `--exclude-queue PATH` | — | 既に受付へ積んだ木の JSON Lines（繰り返し可） |
| `--table PATH` | 必須 | 抜け、または line モードの根の TSV |
| `--enqueue-out PATH` | — | 受付で覆っていない抜け、または実戦の線を舗装する木の JSON Lines（--priority・--tag が必要） |
| `--priority N` | — | 受付の優先度（0〜1000000、受付出力時に必須） |
| `--game-priority TSV` | — | 局ごとの受付優先度（通常モード・`--line` ともに `--enqueue-out` が必要） |
| `--tag VALUE` | — | 受付行の id の接頭辞（`[A-Za-z0-9_-]` の 1〜40 文字、`--line` では 16 文字以内、受付出力時に必須、`--enqueue-out` が必要） |
| `--depth N` | `3` | 出力する木の段数 (1〜20)。次の根の間隔は最大 8 手 |
| `--opp-n N` | `3` | 相手の手番で伸ばす上位の手の数（1〜8） |
| `--stop CP` | `300` | 展開を打ち切る評価値の絶対値（1〜30000） |
| `--rounds N` | `3` | 読み直しの回数（0〜10） |
| `--draw-black CP` | `-70` | 先手番で循環に入る手の値（−30000〜30000） |
| `--draw-white CP` | `70` | 後手番で循環に入る手の値（後手の利得、−30000〜30000） |

対局の各手を `moves.tsv` と照らし、局面の行が無い `no-position` と、局面はあるが実戦の手の行が無い `no-move` を一覧にします。盤・手番・持ち駒の 3 フィールドで直接照合し、反転局面は見ません。手の行は `role` によらず存在すればつながっているとみなします。元データ・棋譜・受付は読み取り専用です。

```bash
cargo run -p tools --bin book_mine -- master game-gaps \
  --master master/moves.tsv --schema master/schema \
  --games games/match.jsonl --games games/event.csa \
  --player MyEngine --table game-gaps.tsv \
  --exclude-queue targets.jsonl \
  --enqueue-out game-gaps.jsonl --tag gaps --priority 20
```

csa_client は meta の `label_black`・`label_white`、pair は各局の手の `engine`、CSA は `N+`・`N-` を対局者名として使います。pair は seeds と同じく、有効な完了ペアだけを採用し、エラーペアや未完了ペアを除きます。csa_client は result 行のある 1 ファイル 1 局が対象です。入力パスはソート・重複排除し、同じ入力からは同じ表と受付行を出します。

`--game-priority` の TSV はヘッダーなしの 2 列 (局名、優先度) です。局名には `--table` の `game` 列の値をそのまま使います (拡張子を除くファイル名、pair は `<ファイル名>_<game_id>`)。同じ局名の棋譜には同じ指定が適用されます。優先度は 0〜1000000 の整数で、小さい方が優先です。TSV 内の重複と入力にない局名はエラーです。TSV にない局には `--priority` を使い、同じ局面・同じ `own` の受付行をまとめるときは、行を出した全局の優先度の最小値を使います。表の `priority` 列には各局の値を出します。`--priority` を省略した場合は空欄です。

JSON Lines の定跡出口は、自分の手で読み筋の先頭が実戦の手に一致した最初の手です。csa_client は `eval.pv`、pair は `eval.pv` (無ければ `eval.last_exact_primary.pv`) を使います。評価値だけで読み筋の無い行や、読み筋の先頭が実戦の手と違う行は使いません。CSA は手と同じ行にカンマで区切ったコメントも別行と同じように読みます。自分の手の後の `'** <評価値> <CSA 形式の読み筋>` で、読み筋の先頭がその手に一致した最初の手を出口にします。値だけのコメントは出口に使いません。その局の自分の側に読み筋つきコメントが 1 つも無い場合だけ、`T` が `--exit-secs` 以上の最初の自分の手に戻し、stderr に注意を 1 行出します。読み筋があっても先頭が実戦と違う場合は、時間判定には戻しません。冒頭の玉の往復も手数に含め、出口が 4 手目以内なら注意を出します。定跡を出る手が無い場合は最後まで照合します。

大会の時間調整のように序盤の決まった手を飛ばしたいときは `--skip-plies <N>` を使います (手数の数え方と出口判定は変わりません)。

既知の終局と不正な手を区別します。JSON Lines の `resign`・`win`・`timeout`・`illegal`・`none`、および `timed_out=true` の行は終局として扱い、その行は照合・出口判定・出力する `game` に含めません。CSA は投了・千日手・時間切れ・入玉宣言・反則・持将棋・中断・手数上限などの既知の `%` 行と `'summary:` で終了します。読めない手・非合法手・未知の終局記号・終局後の手の行はエラーです。出口や `--max-ply` の先も入力検査の対象です。

TSV は `game ply side move kind covered_by key priority` の列です。抜けのある手だけを出し、`covered_by` には覆う受付の id (複数ならカンマ区切り、無ければ空) を入れます。受付行の `root` と追加の根 `roots` を局面として読み、`startpos` や手順つきの指定も受付と同じように解決します。追加の根には主根の `game` を引き継がず、空の手順として扱うため、追加の根だけでは根自身の手も続く手も覆いません。主根に r 手目で着いたとき、r ≤ p ≤ r+depth−1 の p 手目を覆うのは、その行の `game` のいずれかが r〜p 手目の実戦の手と先頭から一致する場合だけです。`game` が短い場合、足りない部分は覆いません。木が実際に伸ばす順位は読みの結果に依存するため、根の一致だけでは被覆にしません。照合では根の SFEN の手数と `own` は問いません。自分と異なる `own` の木も、`game` が一致すれば被覆にします。

受付ファイルは指定順・行順に読みます。同じ id の根の局面・手数・`own` は最初に受け付けた行に固定し、これを変える行を無視して stderr に件数を出します。大小文字だけ異なる id も受付と同じく無視します。その他の欄 (`priority`・`hold`・`game`・`opts`・`roots`・`depth` など) は最後の有効な行を使い、前の行の `game` は合算しません。stderr に各局の抜け数・覆っていない数・定跡を出た手数を出します。

受付出力では、局ごとに覆っていない抜けを手数順に見て、まだ根で覆っていない最小の p 手目を根にし、p〜p+min(depth, 8)−1 を覆います (`game` に入れる実戦の手は最大 8 手のため)。末端の手も覆われるため、連続する抜けがそこで終われば次の根は足しません。次の手にも抜けがあれば、そこを次の根にします。各行には根から実戦の手を最大 8 手入れ、同じ局面・同じ `own` の根は全局を通して 1 本にまとめます (異なる実戦手順を `game` に集約)。id は `<tag>_<対局の短い名前>_<p>_<key の SHA-256 の先頭 10 桁>_<own>` で、対局の短い名前はファイル名 (pair は局 id 付き) の先頭 12 文字を英数字・`_`・`-` にそろえたものです。id は受付の上限 64 文字に収まる必要があります。

元データの照合は一時ディスク索引を使い、受付行は外部ソートで同じ局面・同じ側の手順を集約します。受付行の順序は局面キー・側の順です。棋譜はファイルを順に読み、pair の読み込みでは seeds と同じ有効対局 id の索引と進行中の局の手順を保持します。表と受付の出力は一時ファイルへ逐次書き、全入力の検査が終わってから置き換えます。

### 実戦の線を両側で舗装する `--line`

局面も手も元データにある線を読み直す場合は、上のコマンドに `--line` を付けます。`--player` は省略でき、指定しても無視します。自分が出ていない局も対象にできます。`--line-sides both` は両側、`loser` は負けた側、`winner` は勝った側を対象にします。`--until` と `--exit-secs` は使いません。`--line` を付けない場合の動作は変わりません。

勝敗は JSON Lines の result の `outcome`、CSA の `'summary:` (優先) または終局記号で決めます。CSA の投了・時間切れ・`%ILLEGAL_MOVE` は終局時の手番側の負け、`%+ILLEGAL_ACTION` は先手の負け、`%-ILLEGAL_ACTION` は後手の負け、入玉宣言は手番側の勝ちです。千日手・引き分け・不明は両側に負けた側の規則を適用し、`loser` では両側、`winner` ではどちらも出しません。pair の有効ペアの選別は通常モードと同じです。

各側の根の上限は次のとおりです。判定には `--skip-plies` や `--max-ply` の外側も含む局全体の評価値を使い、評価値の無い手は飛ばします。

- 負けた側: その側から見て `-collapse_cp` 以下になり、その後の評価値つきの手がすべて閾値以下にとどまる最初の手を崩れとします。崩れから `--after-collapse` 手後 (その手を含む、局の最後まで) を上限にします。崩れが無ければ局の最後までです。
- 勝った側: その側から見て `--stop` 以上になり、その後も閾値以上にとどまる最初の手までです。該当する手が無ければ局の最後までです。
- `--max-ply` がこれより小さければ、その手を上限にします。

CSA は両者の `'** <値> ...` を評価値として読み、値だけのコメントも使います。同じ行のカンマ区切りコメントも対象です。JSON Lines は game-pave と同じく、読み筋を伴う exact な値を使い、`last_exact_primary` を優先します。bound や読み筋の無い値は判定に使いません。

両側とも対象範囲の最初の手 (`--skip-plies` の次から) に根を置き、実戦の手数で `min(depth, 8)` 手おきに置きます。例えば skip=0・depth=3 なら各側とも 1, 4, 7 手目、depth=20 なら 1, 9, 17 手目です。根の `own` は側ごとに固定し、相手の手番の局面も根にします。各側の上限を越える根は置きません。`game` には根から `depth` 手分の実戦手順を入れ、局末でのみ短くします。根の上限が stop・崩れ・max-ply でも、手順はその先まで含めます。この手順を道具が根から各局面に追加します。

元データの有無では根を除きません。`--exclude-queue` は通常モードと同じ先頭一致・depth の規則で各実戦手の被覆を調べ、根から出力する `game` の全手が覆われているときだけ受付出力から外します。根と同じ `own` の受付だけを被覆に数えます。複数の同じ `own` の受付が分担して覆っていても除外します。被覆で除外した根も表には残し、次の根の間隔は変えません。

`--line` の表は次の列になります。

| 列 | 意味 |
|---|---|
| `game` | 局名 (pair はファイル名と game_id) |
| `ply` | 根で指す手の手数 |
| `side` | 根の手番 (`b` / `w`) |
| `own` | 出力する木の側。side とは独立 |
| `end_reason` | その側の上限の理由。`stop` / `collapse` / `game-end` (閾値に達しない) / `max-ply` (指定上限の方が小さい) |
| `game_moves` | 根からの実戦手順。空白区切りの USI |
| `covered_by` | 全手が受付で覆われる場合、その受付 id の集合 (カンマ区切り)。一部でも覆われなければ空 |
| `key` | 根の盤・手番・持ち駒 |
| `priority` | この局の受付優先度 |

id は `<tag>_<局の識別>_<根の手数>_<根の局面と手順の短いハッシュ>_<own>` です。局の識別は短い局名と、ファイル名 (basename)・局名・全実戦手順を含む SHA-256 の先頭 10 桁です。同名ファイルでも手順が異なれば識別できます。同じファイル名・局名・手順なら、親ディレクトリや mount 先によらず同じ id になります。根のハッシュも SHA-256 の先頭 10 桁で、id 全体の上限は 64 文字です。`--line` の `--tag` は 16 文字までで、局名の最大 12 文字・手数の最大 10 桁を見込み、入力を読み始める前に検査します。同じ局面・同じ own の根は通常モードと同様に集約し、先頭の行の id を残します。

入力パスはソート・重複排除します。line モードの pair 読込には外部ソートを使い、局数に比例する ID 索引や進行中の全局を保持せず、1 局ずつ処理します。表と受付も一時ディスクへ書き出すため、全局分の出力をメモリに載せません。

## `master game-pave`: 負けた局の崩れまでを定跡につなぐ

**`master game-pave` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ `moves.tsv` |
| `--schema PATH` | — | 元データの語彙・読み条件の検査 |
| `--audit-db PATH` | 必須 | `master audit --out-db` の伝播後の YaneuraOu 形式 DB |
| `--games PATH` | 必須 | tournament の pair JSON Lines。有効な完了ペアだけを採用（繰り返し可） |
| `--exclude-queue PATH` | — | 既に受付へ積んだ木の JSON Lines（繰り返し可） |
| `--table PATH` | 必須 | 1 局 1 行の TSV |
| `--enqueue-out PATH` | — | open の局の抜けをつなぐ、`tree enqueue --from` 用 JSON Lines（--priority・--tag が必要） |
| `--priority N` | — | 受付の優先度（0〜1000000、受付出力時に必須） |
| `--tag VALUE` | — | 受付行の id の接頭辞（`[A-Za-z0-9_-]` の 1〜40 文字、受付出力時に必須、`--enqueue-out` が必要） |
| `--collapse-cp CP` | `150` | 崩れと、伝播値が悪いと判定する正の閾値 |
| `--after-collapse N` | `3` | 崩れの後に含める手数 |
| `--depth N` | `3` | 木の段数 (1〜20)。根の間隔は `min(depth, 8)` 手 |
| `--extend N` | — | 各局で最後に出す根だけに付ける `opts.extend` (0〜200) |
| `--opp-n N` | `3` | 相手の手番で伸ばす上位の手の数（1〜8） |
| `--stop CP` | `300` | 展開を打ち切る評価値の絶対値（1〜30000） |
| `--rounds N` | `3` | 読み直しの回数（0〜10） |
| `--draw-black CP` | `-70` | 先手番で循環に入る手の値（−30000〜30000） |
| `--draw-white CP` | `70` | 後手番で循環に入る手の値（後手の利得、−30000〜30000） |

tournament の pair JSON Lines から、負けた側の崩れを元データと伝播後の値が把握しているかを局ごとに判定します。知らない局には、崩れの先までの抜けをつなぐ木の受付行を出します。版ごとに繰り返すと、既に元データへ入った区間の先へ対象を延ばせます。csa_client の JSON Lines と CSA は、pair JSON Lines 専用であることを示すエラーで拒否します。

```sh
book_mine master game-pave --master moves.tsv --audit-db audited.db \
  --games pair.jsonl --table games.tsv \
  --enqueue-out pave.jsonl --tag pave --priority <N>
```

`own` は局ごとに負けた側です (`black_win` なら `w`、`white_win` なら `b`)。`--player` は使いません。両側の読みを使い、`eval.last_exact_primary.score` を優先し、無ければ `eval` の score / score_cp / score_mate / score_mate_sign を使います。ただし代替の評価値に `score_bound` が付いている手は使いません。`last_exact_primary` があれば `eval.score_bound` にかかわらずそちらを使います。詰みは seeds と同じく勝ち・負けの向きを保ちます。採用する評価値に読み筋が無い手は使いません。手番側から見た値を先手側から見た値にそろえてから、負けた側の値で崩れを調べます。

棋譜のペア・局順と audit DB の局面・手の照合には外部ソートを使います。全局の ID・局面キー・audit の値はメモリに保持せず、棋譜は 1 局分ずつ処理します。audit DB の局面行の手数によってキー順が乱れていても照合できます。一時ファイルには入力件数に応じた空き容量が必要です。一時ファイルは `TMPDIR` (既定は `/tmp`) に置かれるので、`/tmp` が tmpfs の環境では `TMPDIR` をディスク上の場所に向けてください。audit DB は全ての手の行を並べ直すので、大きな DB では並べ直しの時間と一時領域が支配的になります。

判定には各手の `ply` (1 始まり) を使います。

1. `collapse`: 負けた側の値が `-collapse_cp` 以下になり、その後の評価値つきの手がすべてその閾値以下にとどまる最初の手。評価値の無い手は飛ばします。見つからなければ `no-collapse` です。
2. `book_reach`: 最初の手から連続して、元データに実戦の局面・手の行がある最後の手数。`role` は問いません。盤・手番・持ち駒の直接キーだけで照合し、反転局面は見ません。
3. `settled`: 負けた側の手番で `ply ≤ collapse` の実戦手について、元データの `value_kind` が `tree:` で始まり、audit DB のその手の値が `-collapse_cp` 以下なら成立します。audit の値は局面の手番側から見た値なので、後手が負けた局でも符号を反転しません。既定の閾値では `-150` は成立し、`-149` は成立しません。`ply > collapse` の手は対象外です。局面の最善手の値ではありません。main が別の手でも、実戦手の悪さを既に知っていれば成立します。
4. `target_end`: `book_reach < collapse + after_collapse` なら `collapse + after_collapse`、それ以外は局の最後の手。いずれも局の手数が上限です。
5. 状態は `settled` を優先し、未成立で最後まで元データにあれば `disagree` (人による確認が必要)、対象区間の抜けが全部受付で覆われていれば `queued`、残りがあれば `open` です。受付行を出すのは `open` の局だけです。

引き分けは `repetition` (同じ局面が 2 回以上出る) と `draw-other` に分類し、受付行を出しません。繰り返しは最後の着手後の局面も含めて調べ、2 回以上出た局面の最初の出現手数の最小値を `repetition_entry` に入れます。

受付の被覆は game-gaps と同じく、根から対象の手まで `game` の先頭が実戦と一致し、`depth` の範囲内にある場合だけ認めます。根の手数・`own` は問いません。追加の根だけでは覆いません。これは計画上の照合であり、木が停止したり登録できなかったりしていても `queued` になります。`covered_by` で受付 id を確認できます。

open の局では `book_reach + 1` から `target_end` までの抜けのうち、受付でも先に生成した根でも覆わない最初の手を次の根にします。`game` はその根から実戦の手を最大 8 手入れます。id は game-gaps と同じ `<tag>_<局の短い名前>_<手数>_<key の hash>_<own>` です。`memo` は `<局名> の崩れまでの舗装の根 <手数> 手目` です。同じ根・同じ `own` は局をまたいでまとめ、異なる実戦手順を `game` に集約します。`memo` は先頭の局のものを残します。`opts.extend` は大きい方を採用し、他の opts が異なればエラーです。

TSV の列は次のとおりです。値の無い欄は空です。

| 列 | 内容 |
|---|---|
| `game` | game-gaps と同じ `<ファイル名>_<game_id>` |
| `outcome`・`own`・`plies` | 勝敗、負けた側、最後の手数。引き分けの own は空 |
| `collapse`・`book_reach`・`target_end` | 崩れ、元データで連続して届いた手数、対象区間の終わり |
| `settled_ply`・`settled_main_same` | 最初に settled が成立した手数、その局面の main と実戦手が同じか (`true` / `false`) |
| `state` | `no-collapse` / `settled` / `disagree` / `queued` / `open` / `repetition` / `draw-other` |
| `rows` | その局から生成した受付行数 (局をまたぐ統合前) |
| `covered_by` | 対象区間の抜けを覆う受付 id。複数はカンマ区切り |
| `repetition_entry` | 繰り返しの入口の手数 |

入力パスをソート・重複排除し、各ファイルの局を game_id 順に出します。同じ入力なら表・受付行はバイト一致します。棋譜は一時ファイルへ退避して外部ソートし、元データは一時ディスク索引で照合します。audit DB は 1 回だけ走査して局面キーの順に並べ直し、負けた側の手番の照合の要求と突き合わせます。DB 全体はメモリに載せず、SFEN の手数は照合に使いません。

## `master exit-drift`: 定跡を出たときの値と、その後の評価値・勝敗

**`master exit-drift` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 対局で使った版の元データ (13 列) |
| `--schema PATH` | — | 他の master コマンドと同じ語彙・読み条件の検査 |
| `--edition VALUE` | 必須 | 表と要約の先頭の列に入れる版の名前（空文字列・タブ・改行不可） |
| `--games PATH` | 必須 | csa_client の JSON Lines、tournament の pair JSON Lines、CSA。内容で判別（繰り返し可） |
| `--player VALUE` | 必須 | 対象の対局者名の空でない部分文字列。片側だけへの一致が必要 |
| `--exit-secs N` | `2` | CSA で、`--player` の側の読み筋つきコメントが無い局だけに使う出口判定の秒数 |
| `--after N,...` | `10,20,40` | 出口から何手後の評価値を並べるか。1〜1000 を重複のない昇順で指定（カンマ区切り） |
| `--drift-book CP` | `100` | 食い違いの判定に使う定跡の値の下限 (`--player` の側から見た値) |
| `--drift-eval CP` | `0` | 食い違いの判定に使う評価値の上限 (`--player` の側から見た値) |
| `--drift-after N` | `20` | 食い違いの判定に使う手数。`--after` に含める |
| `--table PATH` | 必須 | 1 局 1 行の TSV |
| `--summary PATH` | 必須 | 要約の TSV |

対局の棋譜から、`--player` の側が定跡を出た手、そのときの定跡の値と値の出所、出口から N 手後の評価値、勝敗を 1 局 1 行の表にします。版ごとに、値の出所と値の帯ごとの件数・平均と、「出口の値は良いのに N 手後の評価値が悪い」食い違いの件数を要約します。元データと棋譜は読み取り専用です。

```bash
book_mine master exit-drift --master moves.tsv --schema schema --edition <版の名前> \
  --games games/match.jsonl --games games/event.csa --player MyEngine \
  --table exit-drift.tsv --summary exit-drift.summary.tsv
```

1 回の実行が 1 つの版です。`--master` には対局で使った版の元データを渡し、版ごとに別々に実行して要約を並べます。違う版の元データを渡すと定跡の手の行が見つからない局が増えるので、stderr にその局数と注意を出します。

棋譜の読み方と出口は [`master game-gaps`](#master-game-gaps-対局の手順と元データの抜け) と同じです。出口は `--player` の側の手で、読み筋の先頭が実戦の手に一致した最初の手です (CSA で読み筋つきコメントが無い局は `--exit-secs` 以上考えた最初の手)。評価値は、JSON Lines では読み筋を伴う exact な値 (`last_exact_primary` を優先) を使い、bound や読み筋の無い値は使いません。CSA は `'** <値>` を評価値として読みます。

定跡の値は、出口より前で `--player` の側が最後に指した手 (定跡の手) の元データの行の `evals` の平均です。表の値はすべて評価値です (元データの `evals` は手番側から見た値なので、後手の手は符号を反転します)。N 手後の評価値は、出口の手数 + N 以上で最初の `--player` の側の手の値です。その手に評価値が無ければ空にし、手が無い (局が先に終わった) 場合も空にします。要約ではこの 2 つを分けて数えます。詰みの値は表では `+mate` / `-mate` と書きます。

食い違いは、定跡の値が `--player` の側から見て `--drift-book` 以上で、`--drift-after` 手後の評価値が同じ側から見て `--drift-eval` 以下の局です。先手なら「出口の値 +100 以上なのに 20 手後に 0 以下」、後手なら「出口の値 −100 以下なのに 20 手後に 0 以上」になります (既定)。

表の列:

| 列 | 意味 |
|---|---|
| `edition` | `--edition` の値 |
| `game` | 局名 (game-gaps と同じ。pair は `<ファイル名>_<game_id>`) |
| `own` | `--player` の側 (`b` / `w`) |
| `outcome` | 勝敗 (`black_win` / `white_win` / `draw` など、棋譜の記録のまま) |
| `plies` | 照合した手数 (終局の行を除く) |
| `exit_ply`・`exit_move` | 定跡を出た手の手数と USI の手。出口が無い局は空 |
| `exit_kind` | 出口の手前の様子。`end` (直前の `--player` でない側の手は元データにあり、出口の局面が元データに無い)、`in-book` (出口の局面も元データにある)、`opp-off` (直前の `--player` でない側の手が元データに無い)、`start` (直前にその側の手が無い)、`no-exit` (定跡を出る手が無い) |
| `book_ply`・`book_move` | 出口より前で `--player` の側が最後に指した手。無ければ空 |
| `book_value` | その手の定跡の値。値が無ければ空 |
| `book_kind` | その手の行の `value_kind` (`tree:<K>` は伝播、`single` は直接の読み、`mean:<N>` は読みの平均、`unknown` は出所不明)。`none` は行はあるが値が無い、`no-row` は元データに行が無い、`no-book-move` は出口より前にその側の手が無い |
| `eval_0`・`eval_<N>` | 出口の手と N 手後の評価値 |
| `drift` | 食い違いなら `yes`、判定できて食い違いでなければ `no`。定跡の値が `--drift-book` に届かない局や、評価値が無い局は空 |

要約は `own` (`b` / `w` / `all`)・`value_kind` (`tree` / `single` / `mean` / `unknown` / `none` / `no-row` / `no-book-move` / `no-exit` / `all`)・`book_band` (定跡の値の帯 `<=-150` / `-149..-50` / `-49..+49` / `+50..+149` / `>=+150`、値が無い局は `none`、全体は `all`) の組ごとに 1 行です。`value_kind` の `tree` と `mean` は段数・回数をまとめたものです。列は次のとおりです。

| 列 | 意味 |
|---|---|
| `games` | 局数 |
| `book_n`・`book_mean` | 定跡の値がある局数と平均 |
| `drift_base`・`drift_judged`・`drift` | 定跡の値が `--drift-book` 以上の局数、そのうち `--drift-after` 手後の評価値がある局数、食い違いの局数 |
| `eval_<N>_n`・`eval_<N>_mean`・`eval_<N>_ended` | N 手後の評価値がある局数、平均、局が先に終わった局数。平均では評価値を ±3000 に丸める (詰みの値も ±3000) |
| `black_win`・`white_win`・`other` | 勝敗ごとの局数 |

出口の無い局は `eval_<N>_n` にも `eval_<N>_ended` にも数えないので、`all` の行ではこの 2 つの和が `games` より小さくなることがあります。`own` が `all` の行の平均は、先手の局と後手の局の値を評価値のまま混ぜたものです。

入力パスはソート・重複排除し、同じ入力からは同じ表と要約を出します。棋譜は 1 局ずつ読み (pair JSON Lines は game-gaps の `--line` と同じく外部ソートで局ごとに並べ直し、局数に比例する索引を持ちません)、要約は組ごとの件数と合計だけを持ちます。元データの照合は一時ディスク索引を使います。

## `master game-exits`: 他者の対局を main の線に当てた出口

**`master game-exits` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ `moves.tsv` |
| `--schema PATH` | — | 元データの語彙・読み条件の検査 |
| `--csa-dir NAME=DIR` | 必須 | 棋譜の置き場。DIR の下の `*.csa` を名前の順に再帰的に読む (シンボリックリンクは辿らない)。NAME は表の `sources` に出る名前（英数字・`-`・`_`）。同じ NAME を複数の DIR に付けてよい。重なる DIR を渡すと同じ局を 2 回数える（繰り返し可） |
| `--from YYYYMMDD` / `--to YYYYMMDD` | — | 対局の開始日の範囲 (両端を含む。`--from` は `--to` 以前) |
| `--min-rate NAME=RATE` | — | 置き場ごとのレートの下限。両者のレートが下限以上の局だけを使う。指定の無い置き場はレートで選ばない（繰り返し可） |
| `--rates NAME=TSV` | — | 置き場ごとのレートの表。CSA にレートの行が無い局で使う。同じ NAME の `--min-rate` が無ければ使わない（繰り返し可） |
| `--own-player NAME` | — | レートによらず使う対局者名の部分文字列（自分の対局。繰り返し可） |
| `--target-black CP` | `50` | 先手の出口の目標。定跡の値がこれ未満なら目標割れ |
| `--target-white CP` | `80` | 後手の出口の目標。定跡の値がこれ以上なら目標割れ |
| `--draw-value-black CP` | `-70` | 先手の千日手の値 (先手から見た値)。先手が引き分けた局は、定跡の値がこれより先手に良ければ誤りに数える |
| `--draw-value-white CP` | `70` | 後手の千日手の値 (後手から見た値)。後手が引き分けた局は、定跡の値 (後手から見た値) がこれより良ければ誤りに数える |
| `--instant-secs N` | `1` | 即指しとみなす消費時間の上限 (秒)。小数で書かれた消費時間 (shogizone の `T0.058` など) は秒未満を切り捨てて比べるので、`T1.9` も既定では即指しになる |
| `--prep-run N` | `6` | 出口の後に相手が即指しを続けた手数がこれ以上の局を `opp_run_long` に、合流をつないだ即指しの手数がこれ以上の局を `opp_book_games` に数える |
| `--prep-gap N` | `10` | 相手の即指しの続きの間に、即指しでない相手の手がこの手数以内なら、同じ定跡の続きとしてつなぐ |
| `--after N,...` | `10,20` | 出口から何手後の評価値を平均するか (1〜1000 を小さい順、カンマ区切り) |
| `--table PATH` | 必須 | 出口ごとの表 (TSV)。`--csa-dir` の下には置けない |
| `--summary PATH` | 必須 | 側ごとの辿りの内訳 (TSV)。`--csa-dir` の下には置けない |

```bash
book_mine master game-exits --master moves.tsv --schema schema \
  --csa-dir floodgate=archive/floodgate/2026 --csa-dir other=archive/other/2026 \
  --from 20260921 --to 20261220 \
  --min-rate floodgate=3800 --min-rate other=1500 --rates other=other_rates.tsv \
  --own-player MyEngine --table game-exits.tsv --summary game-exits.summary.tsv
```

各局を、自分が先手の場合と後手の場合の 2 通りで辿ります。自分の手番では、実戦の手が元データの main と同じ間だけ進め、違えばその局から外れます。相手の手番は実戦の手を何でも辿ります。外れた後でも、自分の手番の局面が「自分は main、相手は元データにある手 (役割によらない) を指して初期局面から着く局面」(その先の出口の局面も含む) に入れば、手順前後で main の線に戻ったものとして辿り直します。辿っている間に、自分の手番で元データに局面が無いか main の無い局面に着いたら、そこを出口とします。局面は盤・手番・持ち駒の直接のキーで引き、反転局面は見ません。元データと棋譜は読み取り専用です。

棋譜は平手から始まる局だけを使い、読めない局や指せない手を含む局はその局だけを除きます。勝敗は `'summary:` (優先) と終局の行 (`%TORYO,T0` のような消費時間つきも読む) で決め、投了・時間切れ・反則負け・入玉宣言は勝敗、千日手・持将棋・手数上限・引き分けは引き分けにし、中断 (`'summary:abnormal` を含む) や終局の無い局は使いません。開始日はファイル名の末尾の `+YYYYMMDDhhmmss.csa` (無ければ `$START_TIME:` 行) から取ります。レートは CSA の `'black_rate:`・`'white_rate:` を使い、無ければ `--rates` の表 (ヘッダーなしの `<ID><タブ><レート>`) を、`'rating:<先手の ID>:<後手の ID>` 行の ID、次に対局者名で引きます。評価値は `'**` (直前の手) と `'*` (直後の手) の値を、指し手と同じ行の `'**` も含めて先手から見た値として読み、±3000 に丸めます。レートが数でない局は下限に届かないものとします。

`--table` の列は次のとおりです。出口は `miss_loss` の多い順、`miss_draw` の多い順、`games` の多い順、`ply` の小さい順、`side`、`key` の順に並べます。`ply`・`book_*`・`moves`・`moves_ja` は、その出口に main を指して最初に着いた局 (`--csa-dir` の順、その中は名前の順) の値です。main を指して着いた局が無ければ、`book_*` は下の「出口へ着く手前の main」、`ply`・`moves` は最初に着いた局の値です。

| 列 | 意味 |
|---|---|
| `side` | 自分の側 (`b` / `w`) |
| `ply` | 出口で自分が指す手の番号 |
| `games`・`own_games` | 出口に着いた局数と、そのうち `--own-player` の局数 |
| `sources` | 置き場ごとの局数 (`<名前>:<局数>` のカンマ区切り) |
| `score` | 自分の側の得点の平均 (勝ち 1・引き分け 0.5) |
| `wins`・`draws`・`losses` | 自分の側の勝ち・引き分け・負けの局数 |
| `book_ply`・`book_move`・`book_value`・`book_kind` | 最初に着いた局で、出口の手前に自分が最後に指した main の手数・手・元データの値 (評価値)・`value_kind`。main を指して着いた局が無い出口では、元データで出口の手前の main の値と、その行の `ply` (空なら空欄)。値が無ければ `book_kind` は `none`、自分が main を一度も指さずに着いた局で手前の main も無ければ `no-book-move` |
| `target_miss` | `book_value` が目標を割れば `yes`、届けば `no`、値が無ければ空 |
| `eval_0`・`eval_<N>` と `_n` | 出口の局面と N 手後の局面で、その手と次の手の評価値の平均を局ごとに取り、局について平均した値 (評価値) と局数 |
| `opp_run_max`・`opp_run_long` | 出口の後に相手が即指しを続けた手数の最長と、`--prep-run` 以上だった局数 |
| `opp_book_reach`・`opp_book_games` | 相手が出口の先まで定跡で指したと見られる範囲。出口の直後からの即指しと、考えた手が `--prep-gap` 手以内の後に 3 手以上続く即指し (定跡への合流) をつなぎ、その最後の手までの相手の手数の最長と、つないだ即指しが `--prep-run` 手以上だった局数。1・2 手の即指しは予想手が当たっただけのことが多いのでつながず、間の手数にも入れない。出口の後の相手の手のうち即指しでない手が 4 分の 1 に満たない局は、定跡を抜けた後も考えない速指しのエンジンと見て数えない |
| `opp_off_book` | 出口の直前の相手の手が元データに無かった局数。直前の局面そのものが元データに無い (自分の main の先が切れている) 局も含む |
| `miss_loss` | 自分の側から見て定跡の値がプラスか値が無いのに、自分の側が負けた局数 |
| `miss_draw` | 自分の側から見た定跡の値が自分の側の千日手の値 (`--draw-value-black`・`--draw-value-white`) より良いのに引き分けた局数。千日手・持将棋・手数上限を同じに扱う |
| `miss_win` | 自分の側から見て定跡の値がマイナスなのに、自分の側が勝った局数 |
| `key`・`moves`・`moves_ja` | 出口の局面と、最初に着いた局の初期局面からの手順 (USI と、`1▲７六歩 2△３四歩` の形の日本語) |
| `miss_games` | `miss_loss`・`miss_draw` の局 (`<名前>:<ファイル名>@<その局の出口の手数>` のカンマ区切り。手順前後で合流した局は出口に着く手数が `ply` と違うことがある) |
| `prep_games` | `opp_book_games` の局。形は `miss_games` と同じで、相手の定跡の続きの長い順に最大 20 局 (同じ手数なら先に読んだ局から) |
| `best_games` | 出口の局面の評価値 (`eval_0` と同じ取り方) がある局を、自分の側から見て良い順に最大 20 局 (同じ値なら先に読んだ局から)。形は `miss_games` と同じ |

勝敗の向きの誤りは局ごとに、その局で出口の手前に自分が最後に指した main の値で判定します。main から外れたまま出口に合流した局は、元データで出口へ着く手前の自分の main (自分は main、相手は元データの手で辿ったとき、出口の 2 手前の自分の局面の main。複数あれば局面のキーが最小のもの) の値で判定します。手順前後で同じ出口に着いた局は最後の main が違うことがあるので、`book_value` (最初の局の値) と判定が合わない行があります。`eval_*` は、出口の局面から自分の側の対局者が読んだ値と、その 1 手後に相手が読んだ値の平均です。

`--summary` は側ごとに `games` (使った局数)・`reached_exit` (出口に着いた局数)・`ended_in_book` (辿ったまま終局した局数)・`left_main` (main から外れたまま終局した局数)・`rejoined` (main の線に戻った局数) を出します。標準エラーには置き場ごとの使った局数と、除いた局数を理由 (`date`・`rate`・`no-result`・`not-hirate`・`unreadable`) ごとに出します。

## `master game-reads`: 対局で長く読んだ手を条件つきの読みに変換する

**`master game-reads` のオプション**

3 つの SHA-256 引数の `HEX` は、いずれも 64 桁の 16 進文字列です。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--games PATH` | 必須 | csa_client の JSON Lines。meta と result が 1 つずつの 1 局のファイル（繰り返し可） |
| `--player VALUE` | 必須 | 対象の対局者名の空でない部分文字列。片側だけへの一致が必要 |
| `--engine-sha256 HEX` | 必須 | 対局で使ったエンジンの実行ファイルの SHA-256 (棋譜に残らないので指定する) |
| `--content-sha256 OPTION=HEX` | — | ファイルを指す USI option の内容の SHA-256。指定した option はパスでなく内容で条件の指紋に入る。指定しないファイル型の option はパスのまま入る（`EvalFile` (または `EvalDir`) は必須、繰り返し可、同じ option は重複不可） |
| `--implicit-spsa-sha256 HEX\|absent` | — | エンジンが隣から読む `spsa.params` の SHA-256。置いていなければ `absent`。`tree serve` の条件と同じく `implicit:SPSAParamsFile` として指紋に入る。`SPSAParamsFile` を渡した対局では指定しない。渡した局と渡していない局は別々に実行する（`SPSAParamsFile` を渡していない対局では必須） |
| `--ignore-option VALUE` | — | 条件から外す USI option (定跡の設定など、読みに関わらないもの)。`SPSAParamsFile` は外せない（繰り返し可） |
| `--min-nodes N` | `1000000000` | 変換する読みのノード数の下限 |
| `--schema PATH` | — | 指定すると、`conditions.tsv` に既にある条件の行を `--conditions-out` に出さない |
| `--out PATH` | 必須 | 条件つきの読みの JSON Lines。既にあれば拒否する |
| `--conditions-out PATH` | 必須 | `conditions.tsv` に足す行の候補 (見出しつき)。既にあれば拒否する |

csa_client の JSON Lines (1 ファイル 1 局) から、`--player` の側が対局中に読んだ手を、`tree` の台帳と同じ形の条件つきの読みの行に変換します。出力は [`tree import-journal`](#別の台帳の読みの取り込み) でそのまま読めます。対局の読みは持ち時間で止めたマルチスレッドの読みなので、条件は時間で止めた読み (`stop=time`) として別の指紋になり、`tree serve` の読み (ノード数で止めた読み) とは混ざりません。棋譜・台帳・`conditions.tsv` には書き込みません。

```bash
book_mine master game-reads --games games/a.jsonl --games games/b.jsonl --player MyEngine \
  --engine-sha256 <対局で使ったエンジンの SHA-256> \
  --content-sha256 EvalFile=<評価関数の SHA-256> \
  --implicit-spsa-sha256 absent \
  --ignore-option BookDir --ignore-option BookFile --ignore-option BookMoves \
  --schema master/schema --out game-reads.jsonl --conditions-out conditions_add.tsv
```

条件は meta の `usi_options_black` / `usi_options_white` のうち `--player` の側の USI option から作ります。`Threads`・`USI_Hash` が必要で、`MultiPV` が無ければ 1 とします。`DrawValueBlack`・`DrawValueWhite` は、あれば整数に直して条件と読みの千日手の値に入れ、無ければどちらにも入れません (エンジンの既定のまま)。ノード数の上限は持たず、`stop=time` にします。

変換するのは、`--player` の側の手で、`score_bound` が無く、読み筋の先頭が指した手と同じで、ノード数が `--min-nodes` 以上の読みです。csa_client の記録は評価値が lowerbound / upperbound だったかを残さないので、csa_client の棋譜では bound の値を見分けられず、そのまま変換します。読みは MultiPV 1 本 (指した手、手番の側から見た評価値、深さ) と、実測のノード数・秒数を持ちます。詰みの値は手数 n を ±(30000 − |n|) にします (`mate 0` は負けの側)。定跡の手は評価値が無いので外れます。同じ局面の読みが複数の局にあっても、すべて書き出します。時間で止めた読みは、取り込みでも読み全体 (実測のノード数・秒数を含む) が同じ行だけを重複とみなすので、別の局の読みはそれぞれ別の行として残ります。

各行の tag は棋譜の内容の SHA-256・手数・条件の指紋から作り、出所 (provenance) は `game:<ファイル名>:sha256=<内容の SHA-256 の先頭 16 桁>:ply=<手数>` です。棋譜の置き場を変えても同じ行になります。

条件の名前は `game-<指紋の先頭 8 桁>` です。`--conditions-out` の行は `conditions.tsv` と同じ 13 列で、`stop` は `time`、`eval` は `--content-sha256` の `EvalFile` の値、`note` は `csa_client の対局の読み (<対局者名>)` です。台帳に取り込むかどうかは、この道具では決めません。台帳から 1 局面の読みを選ぶ比べ方は、時間で止めた読みを実測のノード数で比べるので、取り込むとその局面ではノード数の小さい木の読みより上に来ることがあります。取り込む前に、その扱いでよいかを決めてください。

stderr に局数、`--player` の側の手の数、書き出した読みの数と、外した理由ごとの数 (評価値・深さ・ノード数のどれかが無い、bound、読み筋の先頭が指し手と違う、ノード数が下限未満)、条件の数を出します。入力パスはソート・重複排除し、同じ入力からは同じ出力を出します。棋譜は 1 局ずつ読み、出力は一時ファイルに書いてから置き換えます。

## `master main-line`: main 対 main で定跡が切れる所

**`master main-line` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ (`moves.tsv`) |
| `--schema PATH` | — | 語彙の表。行の検査に使う |
| `--table TSV` | — | 辿った手順の表 |
| `--start-moves VALUE` | — | 初期局面から指す合法手を空白区切りで指定（省略時は空） |
| `--kif PATH` | — | 初手からの手順を平手の KIF に書き出す |
| `--values-db PATH` | — | KIF に評価値を付けるための `master audit --out-db` の DB (`--kif` が必須)（--kif が必要） |
| `--max-ply N` | `400` | 初期局面からの手数の上限 (`--start-moves` の手数を含む) |
| `--enqueue-out JSONL` | — | 切れ目 (own=bw) または循環の打開手 (own=b) の木の行 (`tree enqueue --from` の形) |
| `--priority N` | `10` | 木の優先度（0〜1000000） |
| `--tag VALUE` | `mainline` | 木の行の id の接頭辞（`[A-Za-z0-9_-]` の 1〜40 文字、打開の行を出す場合は 31 文字まで） |
| `--depth N` | `6` | 木の段数（0〜20） |
| `--opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--rounds N` | — | 読み直しの回数（0〜10）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |

初期局面または指定手順の後の局面から、手番の側の main (先手の局面では先手の main、後手の局面では後手の main) を交互に指して辿り、
元データの定跡が切れる局面と理由を出します。局面は直接キーで引きます。対局で FlippedBook を使わない場合、
反転キーでだけ元データにある局面ではそこで定跡が切れるので、切れ目として扱います。

```sh
book_mine master main-line --master moves.tsv --table main-line.tsv \
  --enqueue-out main-line.jsonl --tag mainline --depth 6 --priority 10
```

伝播値つきの手順を ramu-shogi の研究ノートで見るには、`master audit --out-db` で作った DB を指定して KIF を書き出します。

```sh
book_mine master main-line --master moves.tsv --start-moves "7g7f 3c3d" \
  --kif main-line.kif --values-db audited.db
```

切れる理由 (reason) は次のとおりです。

| reason | 内容 | 木の行 |
| --- | --- | --- |
| `missing` | 局面が元データに無い (反転キーでも無い) | 出す |
| `flipped-only` | 反転キーでだけ元データにある | 出す |
| `no-main` | 局面はあるが main の行が無い (標準出力に、ある role を出す) | 出す |
| `cycle` | 初期局面や `--start-moves` の途中を含め、既に通った局面 (手数を除く) に戻った | 打開手があれば出す |
| `max-ply` | `--max-ply` 手まで辿った | 出さない |

標準出力には、切れた手数・理由・次の手番、初期局面からの手順 (`moves=`)、切れた局面 (`sfen <局面> <手数>`) を出します。
指定手順の途中の局面が元データになくても指し進めます。非合法手は何手目かを添えてエラーにします。
指定手順の手数が `--max-ply` を超える場合もエラーになります。
表は `ply key move value_black reason` の列を持ちます。ply はその局面までに指した手数 (初期局面が 0) で、辿った手ごとに 1 行 (value_black は main の行の読みの値の平均を評価値、無ければ空) で、
最後に切れた局面の行 (move・value_black が空、reason が理由) を置きます。
指定手順の手も表に含め、その行の `value_black` は空欄にします。

KIF では指定手順の最後の手の後に `*ここから定跡の main` を置き、末尾を `まで<N>手で中断` とします。
各手を指す前の局面とその手を DB で引き、見つかった伝播値を `**評価値=<値>` として手の直後に書きます。
局面の照合には盤面・手番・持ち駒を使います。DB を省略した場合や、直接キーの局面にその手が無い場合は評価値コメントを省きます。
照合した行の評価値欄が空か符号付き 32 ビット整数として読めない場合は、DB のパスと行番号を添えてエラーにします。全手の伝播値が見つかった時点で DB の走査を終えます。
出力には、入力ファイルおよび他の出力と異なるパスを指定してください。

`missing`・`flipped-only`・`no-main` の木の行は、根が切れた局面 (手数は初期局面からの手数 + 1)、id が `<tag>_<根の手数>_<局面の sha256 の先頭 16 桁>_bw`、
memo が `main-line reason=<reason> moves=<手順>` です。木の行を出さない理由のときは、空の JSONL を書きます。

`cycle` では、戻った局面が最初に現れてから終わりまでの先手番の全局面で、main 以外の手を調べます。
評価値がない手と、指した先がこの区間内の局面になる手を除き、読みの平均評価値が最も高い手を選びます。
同点なら手数の浅い局面を優先し、さらに同点なら USI の文字列順で最初の手を選びます。
標準出力に打開手と根を `break=<手> root=sfen <局面> <手数>` の形で出します。候補がなければその旨を表示します。
表の最終行は `cycle` のままです。

打開の木はその手を指す直前の局面を根とし、`own="b"`、`game=[["<手>"]]` とします。
id は `<tag>-<手の USI の sha256 の先頭 8 桁>_<根の手数>_<局面の sha256 の先頭 16 桁>_b`、
memo は `main-line reason=cycle break=<手> moves=<本線の手順>` です。

元データはディスクのバケットに索引化して、辿る局面の行だけを読みます。辿った局面に main が 2 行以上あればエラーにします。

## `master cross-read`: 別のエンジンで読んで main の値と割れる局面を出す

**`master cross-read` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ (`moves.tsv`) |
| `--schema PATH` | — | 語彙と読み条件の表 |
| `--positions TSV` | 必須 | 読む局面の表。見出しの `key` の列の局面を読む (`master main-line`・`master walk` の表をそのまま渡せる) |
| `--along-moves` | off | 表の `moves` の列 (初期局面からの USI 手順、`master walk` の表) の途中の局面もすべて読む |
| `--engine PATH` | 必須 | USI エンジンの実行ファイル |
| `--engine-option Name=Value` | — | 追加の USI オプション（任意、繰り返し可）。`Threads`・`USI_Hash`・`Hash` は指定不可。各エンジンは 1 スレッドで動き、置換表は `--hash` で指定する。エンジンに無いオプションは無視される |
| `--go VALUE` | `nodes 10000000` | `go` に続ける指定 |
| `--hash N` | `256` | エンジン 1 つあたりの置換表のサイズ（MB） |
| `--parallel N` | `1` | 同時に動かすエンジンの数（1 以上、各 1 スレッド） |
| `--timeout-secs N` | `600` | 1 局面の読みの上限秒数 |
| `--gap CP` | 必須 | 割れの閾値。手番の側から見て、別のエンジンの値が main の値よりこれ以上低い局面に印を付ける（1 以上） |
| `--table TSV` | 必須 | 局面ごとの表 |
| `--enqueue-out JSONL` | — | 印の付いた局面を根にした木の行の案（`--tag`・`--priority` が必要） |
| `--tag VALUE` | — | 木の行の id の接頭辞（`[A-Za-z0-9_-]` の 1〜40 文字） |
| `--priority N` | — | 木の優先度（0〜1000000） |
| `--depth N` | `6` | 木の段数（1〜20） |
| `--opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--rounds N` | — | 読み直しの回数（0〜10）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）。省略時は `opts` に書かず、受付の既定に従う |

`master main-line` や `master walk` の表にある局面を、元データとは別のエンジン (別の評価関数の NNUE や DL エンジンなど、USI で動く任意のエンジン) で読み、元データの main の値と大きく割れる局面を、木の根の候補として並べます。別のエンジンの値は元データにも台帳にも書き込みません。表と、木の行の案 (`tree enqueue --from` の形) を出すだけで、受付には積みません。

```bash
book_mine master cross-read --master moves.tsv --positions walk.tsv --along-moves \
  --engine /path/to/engine --engine-option EvalFile=/path/to/eval.bin \
  --go "nodes 10000000" --parallel 4 --gap <閾値> \
  --table cross.tsv --enqueue-out cross.jsonl --tag xread --priority 100
```

読むのは、表の局面 (と `--along-moves` の途中の局面) のうち、元データに main の行がある局面だけです (同じ局面は 1 回)。main の行が無い局面と、main の行に手数 (`ply`) が無い局面は飛ばし、それぞれの数を stderr に出します。局面の手数は元データの main の行の `ply` を使います。局面ごとに `usinewgame` を送るので、どのエンジンがどの順に読んでも置換表は持ち越しません。

main の値は main の行の `evals` の平均 (偶数丸め) です。別のエンジンの値は、最後に読み筋つきで出た bound の無い評価値です (bound の付いた値で止まった読みは、その前の bound の無い値を使います)。詰みは手数 n を ±(30000 − n) にします。差 `gap_side` は手番の側から見た「main の値 − 別のエンジンの値」で、`--gap` 以上なら印を付けます。値の無い局面には印を付けません。

表の列は `key`・`ply`・`side` (手番)・`main` (main の手)・`book_value_black` (main の値、評価値)・`book_kind` (main の行の `value_kind`)・`other_value_black` (別のエンジンの値、評価値)・`other_bestmove`・`other_depth`・`other_nodes`・`gap_side`・`flag` (印は `1`)・`error` (読みに失敗した理由) です。行の順は表の局面の順です。

木の行は、印の付いた局面を根に、`own` をその局面の手番にします。id は `<tag>_<手数>_<局面の SHA-256 の先頭 16 桁>_<own>`、memo は `cross-read gap=<差> main=<main の手> other=<別のエンジンの最善手>` です。

1 局面の読みに失敗したとき (上限の秒数を超えた、エンジンが落ちたなど) は、その局面を `error` に理由を書いた値の無い行として残し、エンジンを起動し直して次の局面へ進みます。エンジンを起動できないときは全体をエラーで終え、表は書きません。stderr に印の数、読みに失敗した局面の数、値の無い読みの数を出します。読む局面の一覧と読みの結果は、局面の数に比例するメモリを持ちます (1 局面あたり数百バイト。重複を除く局面の集合は表を読む間だけ持ちます)。読みに 1 局面あたり数秒かかるので、読み切れる局面の数 (数十万まで) ではメモリは問題になりません。エンジンへ渡す局面は並列数の 2 倍までしか先に積みません。

## `master exit-report`: 版ごとの出口の報告

**`master exit-report` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ。RAMU の最後の手の値と出所を引き、出口の先を辿る |
| `--schema PATH` | — | 語彙の表 |
| `--walk TSV` | 必須 | `master walk --table` の表 (先手・後手の両方を含めてよい) |
| `--own-alts` | off | 自分が main だけを指す walk で、自分の手番の局面から、止まりの局面も含めて重みによらず alt を拾う。main に替えられるか確かめるため、値の絶対値が `--settle-cp` 未満か値なしで、同じ根・同じ own の木が未受付なら、alt を指した直後の相手の手番を根にして積む。alt の行から `game` は追加せず、根では `opp_n` の手を読む |
| `--rejoin TSV` | — | `master rejoin --table` の表 |
| `--bridge TSV` | — | 同じ `master audit --bridge-replies` の `--bridge-table`（--bridge-audit が必要） |
| `--bridge-audit TSV` | — | 同じ `master audit --bridge-replies` の `--table`（--bridge が必要） |
| `--box NAME=DIR` | — | 台の受付と進みの写し。DONE の木を受付ありと数える（繰り返し可） |
| `--queue-box NAME=DIR` | — | 受付管理から書き出した写し。貸し出し前の待ちも受付ありと数える（繰り返し可） |
| `--min-weight X` | `0.008` | walk の止まりを載せる重みの下限（有限の非負数） |
| `--gap-min-weight X` | `0.001` | 伝播の切れ目と rejoin を載せる重み (来る割合) の下限（有限の非負数） |
| `--gap-line CP` | `40` | main が 1 位から負ける差がこれ以上なら、補いで main が替わる局面とみなす |
| `--target-black CP` | `50` | 先手の出口の目標。評価値がこの値以上なら達成 |
| `--target-white CP` | `80` | 後手の出口の目標。評価値がこの値未満なら達成 |
| `--settle-cp CP` | `300` | 一本道と代替手の決着に使う評価値の絶対値の下限 (1〜30000) |
| `--settle-run N` | `1` | 一本道の末尾で同じ符号のまま下限を満たす連続局面数 (1〜10) |
| `--settle-max-plies N` | `400` | 出口の局面から一本道を辿る手数の上限 (0 は出口で打ち切り) |
| `--table TSV` | — | 全行の表の出力先。`--table`・`--markdown`・`--enqueue-out` のいずれかが必要 |
| `--markdown MD` | — | 全行の報告の出力先。`--table`・`--markdown`・`--enqueue-out` のいずれかが必要 |
| `--enqueue-out PATH` | — | good を除く未受付の出口を木の計画 (JSON Lines) に書く |
| `--exclude-queue PATH` | — | 既存キューの根と game の途中の局面を受付ありとして除く。hold の行は表示のみ（--enqueue-out が必要、繰り返し可） |
| `--exclude-through PATH` | — | 指定の局面を通る出口を積み荷から除く。1 行 1 局面キー (盤・手番・持ち駒)（繰り返し可） |
| `--depth N` | `6` | 木の段数 (0〜20)（--enqueue-out が必要） |
| `--tag VALUE` | `exit-report` | id の名前。[A-Za-z0-9_-] の 1〜40 文字（--enqueue-out が必要） |
| `--opp-n N` | — | 相手の手番で伸ばす上位の手の数（1〜8）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop CP` | — | 展開を打ち切る評価値の絶対値（1〜30000）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--stop-run N` | — | `--enqueue-out` の木を同じ符号で打ち切り値に達した連続 N 局面で止める (1〜10)。省略時は `opts.stop_run` を書かず受付の既定に従う（--enqueue-out が必要） |
| `--rounds N` | — | 読み直しの回数（0〜10）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-black CP` | — | 先手番で循環に入る手の値（−30000〜30000）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--draw-white CP` | — | 後手番で循環に入る手の値（後手の利得、−30000〜30000）（`--enqueue-out` が必要）。省略時は `opts` に書かず、受付の既定に従う |
| `--enqueue-heavy-weight X` | `0.05` | 重い出口の重みの下限 (有限の非負数)（--enqueue-out が必要） |
| `--enqueue-priority-heavy N` | `1` | 重みが `--enqueue-heavy-weight` 以上の出口（alt を除く）の priority (0〜1000000、小さいほど先)（--enqueue-out が必要） |
| `--enqueue-priority-miss N` | `4` | 重みが `--enqueue-heavy-weight` 未満で、目標未達・未決着・rejoin のいずれかに該当する出口（alt を除く）の priority (0〜1000000、小さいほど先)（--enqueue-out が必要） |
| `--enqueue-priority-other N` | `7` | 上記以外の出口（alt を除く）の priority (0〜1000000、小さいほど先)（--enqueue-out が必要） |
| `--enqueue-priority-alt N` | `7` | alt の木の priority（0〜1000000、小さいほど先）。alt には重みによる優先度を適用しない（--enqueue-out が必要） |
| `--title VALUE` | 空文字列 | 報告の見出しの版の名前 |

`master walk` の止まりと、伝播の切れ目 (`master audit --bridge-replies`)・定跡に戻る手 (`master rejoin`) の表を合わせて、
出口を有望・未決着・塞ぎたい・浅い・値の出所が弱いに分けた表と Markdown の報告を出します。

```sh
book_mine master exit-report --master moves.tsv --walk walk.tsv \
  --rejoin rejoin.tsv --bridge bridge.tsv --bridge-audit bridge_audit.tsv \
  --box box-a=/path/to/box-a --queue-box waiting=/path/to/waiting \
  --title v59 --table exits.tsv --markdown exits.md
```

walk の止まり (stop が own・out・rare・max、重み `--min-weight` 以上) は、手順の中で RAMU (表の side) が最後に指した手を元データで引き、
その手の evals の平均 と value_kind で分けます。

| class | 条件 |
| --- | --- |
| `good` | stop が own 以外で、value_kind が `tree` で始まり目標に届き、出口からの一本道が決着している |
| `unsettled` | stop が own 以外で、value_kind が `tree` で始まり目標に届くが、出口からの一本道が決着していない |
| `bad` | stop が own 以外で、value_kind が `tree` で始まり目標に届かない (値が無いものを含む) |
| `shallow` | stop が own (相手のよくある応手が定跡に無い)。値は直前の RAMU の手の値で、出口の値ではない |
| `weak` | stop が own 以外で、value_kind が `tree` で始まらない |
| `gap` | bridge の表の局面のうち、walk の重みが `--gap-min-weight` 以上で、補った値 (bridged_black) が目標に届かないか、audit の gap が `--gap-line` 以上 |
| `rejoin` | rejoin の表の行のうち、戻った先の値が目標に届かず、来る割合 (weight × rejoin_games / dig_games) が `--gap-min-weight` 以上 |
| `alt` | `--own-alts` で載せる代替手。根は alt を指した直後の相手の手番の局面で、手順には alt を含め、`extra` に alt と main の手を出す。異なる局面から合流する場合も、同じ根は 1 行にまとめる。根の手数が浅い順、同じ手数では main との値の差が小さい順。値の差が不明な手は同じ手数の末尾に載せる |

stop が out・rare・max の行は、出口から元データの一本道を辿ります。先手番・後手番とも main を選びます。stop が own の行は出口で止めます。main が無ければ、手番側から見た evals の平均が最も高い alt を選びます (値なしは値ありの後、同値なら表で先の行)。bench・record は辿りません。
辿れる手がなくなったとき、末尾の `--settle-run` 局面すべてで評価値の絶対値が `--settle-cp` 以上で、符号が同じなら決着です。出口で選んだ手の値を 1 局面目とし、局面数が足りない場合や末尾の必要な区間に値のない手がある場合は未決着です。出口に元データの行がない場合だけ、RAMU の最後の手の値を 1 局面分として使います。
例えば、報告と積む木の両方で絶対値 200 以上を同じ符号で 2 局面求めるには、`--settle-cp 200 --settle-run 2` と `--stop 200 --stop-run 2` を併せて指定します。
同じ局面 (盤・手番・持ち駒が一致) に戻るか、合法手の無い局面に着いた場合も決着とします。上限の手で千日手の筋や詰みに着けば決着とし、それ以外で上限に達した場合は打ち切ります。決着の判定で分類が分かれるのは、目標に届いた `tree` の出口 (good / unsettled) です。

gap は RAMU の側 (walk の side) が局面の手番と一致する組だけを判定します。bridge の値は、その局面の手番側を RAMU としたグラフの値だからです。重みは、その側の行のうち、その局面を通るか止まりの局面とする行の重みの和 (1 行で同じ局面は 1 回) で、手順もその側の最初の行から取ります。手番でない側の辿りの重みや経路は使いません。目標と audit の main と 1 位の差は、どちらも局面の手番側で判定します。audit の表は、重みの下限以上で gap が `--gap-line` 以上の局面の行だけを持ちます。
rejoin の表は手順を持たないので、手順は walk の表でその局面を通る行 (RAMU の側の行を優先、同じ側の中では最初の行) から取ります。walk が通らない局面は手順なしです。

局面の番号は、表でも報告でも全部の class で同じ数え方です: 何手目 (`move_number`) = その局面で次に指す手の番号 (初期局面の手が 1)。先手番の局面は奇数、後手番の局面は偶数です。
局面は、walk の止まりでは止まった局面、rejoin では RAMU が指す局面、gap では bridge の局面 (RAMU の手番) です。止まった局面の手番は、own が RAMU、out・rare が相手で、max は `master walk --max-ply` の偶奇によります。
手順のある行は「手順の手数 + 1」を何手目にします (同じ局面に別の手数で着く手順があるので、rejoin の表の ply とは同じ偶奇で違う数になりえます)。手順のない rejoin の行は表の ply です。
bridge・rejoin の表の ply は空でもよく (元データの ply が空の局面)、手順があれば手順から数えます。手順も ply も無い rejoin の行は何手目が不明で、表の `move_number` は `-`、報告は `後手 ? 手目` と手番だけ書きます。
手番と何手目の偶奇が合わない行、何手目が 0 の行、手順の手数と合わない行、walk の ply が手順の手数と違う行、bridge・rejoin の空でない ply が 0 か、偶奇が局面の手番と合わない行があれば、何も書かずにエラーで止まります。
一本道を調べる行は、walk の key が手順の末尾の局面と一致することも確かめます。`path` の照合では、辿った手順の末尾が根の局面と一致することを確かめます。

表は `class side turn move_number weight value_black kind target queued key moves extra path enqueue` の列を持ち、class の順に重みの大きい順 (同じ重みは入力の順) です。
side は RAMU の側、turn は key の局面の手番 (b / w)、move_number は上の何手目 (不明なら `-`) です。moves は初期局面から key の局面までの手順 (USI) で、手順なしの行は `-` (空は初期局面) です。
queued と Markdown の受付は、同じ根・同じ側の段 1 以上の受付の木 (`id (台, 状態)`、状態は DONE・NOT_READY・failed・hold・rejected・waiting・unknown・read/requested、bw の木は両方の側) を表示します。無ければ「なし」です。根を続きの先へ移す条件を満たす行では、`--enqueue-out` の有無にかかわらず、出口と続きの先の両方の根を照合し、続きの先の一致には「(続きの先)」を添えます。rejoin の行は、局面・RAMU の手の後の dig の局面・戻った先の局面を根にした木です。`--exclude-queue` の一致も id を表示します。
path は、初期局面から積み荷の根に着く直前まで、指す前の各局面を元データの直接キー (盤・手番・持ち駒) で照合した結果です。相手の手番も局面の行を確認し、side の手番では指した手の main または alt の行も確認します。出口から続きの根へ移す手と、rejoin で dig に入る 1 手も含めます。根の行は不要です。全部あれば `ok`、欠けた局面や手は手順の順に `pos:21,move:35` のように列挙します。手順なしは `-` です。good や受付で除いた出口についても、同じ規則で出口または作れる続きの根までを照合します。
enqueue は、出力した積み荷の id、`good`、照合で除いた場合の `covered:<id>(<台>,<状態>)`、指定の局面を通った `excluded-through`、根の手数を決められない `no-move-number` のいずれかです。`--exclude-queue` の一致は `covered:<id>(exclude-queue,listed)` です。`--enqueue-out` を省略した場合は good を `good`、通過局面で除外する行を `excluded-through`、その他を `not-requested` と表示します。

extra は class ごとの欄 (walk は stop、gap は main・plain_black と、gap が `--gap-line` 以上なら best・best_value_black、rejoin は move・expected_black・rejoin_move・rejoin_main・rejoin (戻った先の局面)) です。
stop が out・rare・max の行には `settle_plies` (出口から辿った手数)、`settle_black` (末端の値、評価値。値なしは空欄)、`settle_end` (止まった理由。辿れる手が無い `missing`、千日手の筋 `repetition`、詰み `mate`、手数上限 `max`) も出します。
報告は 1 (good)・1b (unsettled)・2a (bad)・2b (gap、`--bridge` のときだけ)・2c (rejoin、`--rejoin` のときだけ)・3 (shallow)・4 (weak) の節で、手順を漢字の棋譜で書きます。
1・1b・2a・4 の「元データの続き」欄には、辿った手数・末端の先手値・止まった理由を出します。
walk の止まりの節は「出口の局面」の列に手番と何手目と手番の側を (`後手 14 手目 (RAMU)`、`先手 15 手目 (相手)`)、2b・2c は「局面 (RAMU の手番)」の列に手番と何手目を書きます。
2c は RAMU の手・相手の手・戻った先の main も漢字の棋譜で書き、手順なしの行は手順の欄に「手順なし」と書いて手を USI のまま載せます。
標準出力には class ごとの行の数を出します。
`--own-alts` では Markdown の alt の節に「alt の直後 (相手の手番)」と「alt を含む手順」を載せ、標準出力に `alt=` の件数も出します。
alt は各手に値が 1 つだけなので `--settle-run` は使いません。alt の着手後に合法手が無い場合は決着です。合法手がある場合、除外局面を通らない alt のうち、値が無いか絶対値が `--settle-cp` 未満のものが 1 つでもあれば、その根を積みます。
合流した行の値・値の出所・main との差は、除外局面を通らない候補から未決着を優先し、main との差が小さい順、先手値、値の出所の順で選びます。すべての経路が除外局面を通る場合は、その中で同じ順に選びます。
決着した根は、受付・通過局面に該当しなければ `enqueue` が `settled` になります。

### 出口から木の計画を出す

```sh
book_mine master exit-report --master moves.tsv --walk walk.tsv \
  --rejoin rejoin.tsv --bridge bridge.tsv --bridge-audit bridge_audit.tsv \
  --box box-a=/path/to/box-a --markdown exits.md \
  --enqueue-out exits.jsonl --tag edition --depth 6 --opp-n 3 \
  --exclude-queue already_planned.jsonl --exclude-through fixed.keys
book_mine tree enqueue --state /path/to/state --from exits.jsonl
```

出す行は一次の案です。積む前に定跡の判断で直してください。`--exclude-queue`・`--tag`・`--depth`・読み条件・priority 関連引数の明示指定には `--enqueue-out` が必要です。

対象は報告に載った unsettled・bad・gap・rejoin・shallow・weak と、未決着の alt の行です。own は常に報告の side (RAMU の側) です。

`--exclude-through fixed.keys` を使うには、固定したい区間の局面キーを元データの `key` 列と同じ形で 1 行ずつ書きます。手数は付けず、空行と `#` から始まる行は読み飛ばします。不正なキーがあればエラーで止まります。
初期局面から表の `moves` を辿って出口自身までを直接キーで照合します。手順不明なら出口自身を照合し、反転キーや出口から先の手順は照合に使いません。
alt を含めて同じ根に着く手順が複数ある場合は、除外局面を通らない最初の手順を使います。どの手順も除外局面を通る場合は、表で最初に現れた手順を使います。
該当の出口は TSV と Markdown に残り、積み荷から外れます。受付にも一致する場合は、積み荷を作るときの `covered` 判定が優先です。
この引数を指定すると、Markdown に `enqueue` 欄と除外件数を、標準出力に `excluded_through` を出します。
`--enqueue-out` を省くと受付照合前の除外件数を表示するため、受付ありの `covered` が優先される積み荷の作成時とは件数が異なることがあります。

| 分類 | 根 | 根の手数 | game |
| --- | --- | --- | --- |
| unsettled / bad / weak | 元データの行が無い局面まで 1 手以上辿り、そこで未決着なら、その局面。それ以外は出口 | 根を移した場合は move_number + settle_plies。出口なら move_number | 空 |
| shallow | 報告の key | move_number | 空 |
| gap | 報告の key | move_number | `[[main]]` (best があっても main) |
| rejoin | key から RAMU の move を指した後の dig の局面 (相手の手番) | move_number + 1 | `[[rejoin_move]]` |
| alt | 報告の key (alt を指した直後の相手の手番) | move_number | 空 |

積み荷の根が移るのは、`settle_end=missing`、`settle_plies` が 1 以上、末尾が `--settle-cp` と `--settle-run` の決着条件を満たさず、末端の局面に元データの行が無いときです。末端に bench・record だけがある場合、決着した場合、上限で打ち切った場合、続きが 0 手の場合は出口を根にします。表と Markdown の局面・手順は walk の出口を示します。

受付の照合は、出す根と同じ局面・同じ own の段 1 以上の木が対象です。bw の木は両側に数えます。
`--box NAME=DIR` は台の写しを受け取り、DONE の木だけを受付ありと数えます。進みの記録が無い木や、進みが終了を示していても状態ファイルで同じ世代の DONE・NOT_READY を確認できない木は `unknown` と表示します。受付管理からの書き出しは `--queue-box NAME=DIR` に切り替えてください。進みと状態のファイルが無い書き出しは、貸し出し前の待ち (`waiting`) として扱います。進みのファイルがある書き出しは記録された未着手・読みかけ・DONE を数えます。
hold・失敗・拒否・NOT_READY・状態不明は受付ありの照合から外し、表には表示します。台の拒否行は `fetch/targets.status.json` の拒否範囲と id で判別します。受付管理の書き出しは元の拒否行を除いたものを使います。
`--exclude-queue` は段 1 以上の木の根に加え、game の途中の局面 (depth + 1 手まで、その木の own の手番の局面) も照合します。hold は表示のみです。この JSONL 自体は受付状態を持たないため、hold 以外の掲載行は受付ありとみなします。
根を続きの先へ移す行は、出口の根にも読みかけ・待ちの `--queue-box` と `--exclude-queue` を照合します。出口の受付が DONE の木だけなら、続きの先に一致がなければ出します。どちらの根で除いた行も「照合除外」に数えます。
rejoin の積み荷も dig の根と own で照合します。報告の受付欄は元の局面・戻った先も表示の照合に使うので、その木しか無い場合は dig の計画を出します。
move_number が不明な行は根の手数を作れないので出さず、標準出力で件数を示します。

class が `alt` の行には、重みや目標達成の有無にかかわらず `--enqueue-priority-alt` を使います。それ以外の行の priority は次の順で決めます。

1. 重みが `--enqueue-heavy-weight` 以上なら `--enqueue-priority-heavy` (目標に届いていても適用)。
2. それ以外で class が unsettled (未決着) または rejoin (戻った先の値が未達) の行、もしくは値が目標に届かない行は `--enqueue-priority-miss`。weak・bad は出口の値で判定し、根を移した後も同じ規則を使います。
3. その他 (値なしも含む) は `--enqueue-priority-other`。

同じ (根の局面, own) は 1 行にまとめ、game は初出順で重複なく合併し、priority は最小、根の手数は最小にします。手数の分からない行も、同じ根の行があればそこにまとめます (手数なしに数えるのは、まとめる先も無い行だけです)。
memo は先の分類 (unsettled → bad → gap → rejoin → shallow → weak)、同じ分類なら重い行を代表にし、分類・何手目・評価値・出所・重みと、まとめた件数を短く記します。続きの先へ移した行があれば、最初の該当行から「元データの続き N 手の先 (M 手目の出口から)」も記します。
memo の末尾の `path=[分類@何手目=照合結果; ...]` は、同じ根にまとめた行も含めて寄与したすべての出口を記録します。手数不明は `-` です。
id は `master walk` と同じ `queue_id(tag, 根の手数, 根の key, own)` で、`<tag>_<手数>_<key の SHA-256 先頭16桁>_<own>` です。
出力は代表の分類順、同じ分類では重みの大きい順 (同じ重みは入力順) です。

全行を `tree enqueue` と同じ検査に通してから一時ファイル経由で書きます。出力先どうし、および master・walk・rejoin・bridge・bridge-audit・schema・box の入力・exclude-queue・exclude-through と出力先が同じファイルなら拒否します。
標準出力には出した行数・照合で除いた元の行数・手数不明で出せなかった行数・統合で減った行数・続きの先に根を移した元の行数 (照合・統合の前に集計) を 1 行で追加します。`path_not_ok` は、`ok` 以外の出口が 1 件以上寄与した出力 JSONL の行数です。`master_sha256` と `enqueue_sha256` は読み込んだ元データと書き出した JSONL の SHA-256 です。

`master audit --bridge-enqueue-out` は伝播の切れ目から計画を作り、gap の計画は重なります。版ごとの出口の報告から good 以外をまとめて積むときは `exit-report --enqueue-out` を使います。

## `master opening-report`: 戦型の候補を比べる表

**`master opening-report` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ。RAMU の手番で指す main と、出口の値・出所を引く |
| `--schema PATH` | — | 語彙の表 |
| `--candidates TSV` | 必須 | 候補の表 (下記) |
| `--opp-freq PATH` | — | 相手の手。`master walk` と同じ |
| `--opp-book PATH` | — | 相手の手。`master walk` と同じ |
| `--opp-records PATH` | — | 強い対局の棋譜 (`master walk --opp-records` と同じ形)。局面ごとの局数と得点、危ない局面の判定に使う |
| `--danger TSV` | — | 危ない局面の表。列 `side`・`key` (手数を除いた SFEN) を名前で引き、ほかの列は読まない。`#` で始まる行は注 |
| `--min-games N` | `3` | 辿り方。`master walk` と同じ意味と既定 |
| `--max-ply N` | `80` | 辿り方。`master walk` と同じ意味と既定 |
| `--weight-floor X` | `1e-5` | 辿る枝の重みの下限（有限の非負数） |
| `--opp-book-diff CP` | `30` | 大きい定跡で最善の値から許す差の上限（0 以上） |
| `--opp-book-best X` | `0.9` | 最善手全体の重み（0〜1）。同値の最善手で等分し、残りを差の上限内の他の手で等分する。最善手しかなければ全体で 1 |
| `--opp-book-first` | off | 辿り方。`master walk` と同じ意味と既定（--opp-book が必要） |
| `--cont-max N` | `100` | 辿り方。`master walk` と同じ意味と既定 |
| `--records-min-rate X` | `3800.0` | 集計する対局の両者に適用するレートの下限（有限値） |
| `--records-max-ply N` | `130` | 1 局あたりに調べる手数の上限 |
| `--danger-games N` | `10` | 強い対局で局数が N 以上、RAMU の側の得点が S 未満の局面を危ない局面とみなす |
| `--danger-score X` | `0.2` | 強い対局で局数が `--danger-games` 以上、RAMU の側の得点がこの値（0〜1）未満の局面を危ない局面とみなす |
| `--black-score X` | `0.8` | 先手の候補で別に数える、出口かその 10・20 手前の局面 (局数 `--danger-games` 以上) の先手の得点の上限（0〜1） |
| `--exclude-queue PATH` | — | 既に積んだ木のキュー。読みを足す候補に、同じ根・同じ側の木の id を書く (`master walk --exclude-queue` と同じ照合)（繰り返し可） |
| `--top N` | `20` | 危ない局面の一覧に候補ごとに、読みを足す候補の一覧に側ごとに載せる数 |
| `--list-min-weight X` | `0.001` | 危ない局面の一覧に載せる重みの下限（有限の非負数） |
| `--reply-min-share X` | `0.01` | 分岐の後の相手の手で、割合がこれ未満の手を「その他」にまとめる（有限の非負数） |
| `--table TSV` | — | 候補ごとの表の出力先（`--markdown` と少なくとも一方が必須） |
| `--markdown MD` | — | 報告の出力先（`--table` と少なくとも一方が必須） |
| `--title VALUE` | 空文字列 | 報告の見出しの版の名前 |

戦型の候補ごとに、RAMU の手番の決めた局面では main の代わりに決めた手を指し、相手は `master walk` と同じ頻度で初期局面から辿って、
出口の値・値の確度・強い対局の実績・危ない局面を通る重み・分岐の後の相手の手を比べる表と Markdown の報告を出します。辿りは `master walk` と同じ実装で、候補ごとに RAMU の側だけを辿ります。元データは書き換えません。

```sh
book_mine master opening-report --master moves.tsv --schema schema \
  --candidates candidates.tsv --opp-freq strong_games.db --opp-book big.ybb \
  --opp-records games.jsonl.gz --danger danger_positions.tsv \
  [--exclude-queue targets.jsonl] --title v66 --table opening.tsv --markdown opening.md
```

候補の表は見出し `name side override` のタブ区切りです。`#` で始まる行と空行は読み飛ばします。
`side` は RAMU の側 (`b` / `w`)、`override` は `<手順>:<手>` を `;` で区切った並びで、初期局面から手順 (USI を空白区切り、空なら初期局面) を指した局面 (RAMU の手番) では main の代わりにその手を指します。
手順違いで同じ局面に来ても同じ手を指します。`override` が空なら今の main で、列ごと省いてもよい (末尾のタブが無い 2 列の行)。名前の重なり、RAMU の手番でない局面、指せない手、同じ局面の重なりはエラーで止まります。

```text
name	side	override
今の main	b
初手 ▲７六歩	b	:7g7f
▲２六歩 △８四歩 で ▲７六歩	b	2g2f 8c8d:7g7f
▲２六歩 に △３二金	w	2g2f:4a3b
```

数え方 (重みは候補ごとの辿り全体を 1 とした割合):

- 値は出口の局面までに RAMU が最後に指した手の、元データの行の evals の平均 です。その手 (override の手) に元データの行が無ければ値なしで、手前の手の値は使いません (main だけの辿りでは `master exit-report` と同じ値)。値の無い出口は平均・分位に入れず、`no_value` に数えます。
- 値の出所は value_kind で、`tree:N` の N が 6 以上・3〜5・1〜2、`single` (直接の読み)、`mean:N`、`unknown` (出所の記録なし)、値なしに分けます。止まりの種類は `master walk` と同じ own・out・rare・tiny・max です。
- 千日手は、辿りの循環 (1 回目の辿りで指した手の行き来の強連結成分) の中の局面で `--max-ply` に達した重み (循環を回り続けた重みの目安。ちょうど max の手数で初めて循環に入った重みも入る) と、own の出口で外部定跡の最善を両者が指し続けた手順 (`master walk` の `cont`) が同じ局面に戻る重みです。1 度だけ回って循環を抜けた重みは数えません。
- 危ない局面を通る重みは、辿りの途中か出口で、強い対局の判定 (`--danger-games`・`--danger-score`) か `--danger` の表の局面を通った重みです。両方・片方ずつも出します。`--danger` の局面は手数が付いていてもよく、辿りと同じ書き方に直して照らします。標準出力に、表の局面のうち同じ側の候補の辿りで来るものの数を側ごとに出します。
- 分岐は override の手の行き先の局面 (相手の手番) です。override が無ければ、main の辿りで最初に来る相手の手番の局面 (後手なら初期局面) です。別の override が手順違いで同じ局面に着くなら 1 つの分岐にまとめます。分岐ごとに、来た重み、相手の手ごとの割合とその先の出口の値の中央値を出し、どれかの分岐で最も多い手以外に進んだ重み (1 本の重みにつき 1 回) を「外す重み」にします。
- 出口の値・危ない局面・分岐の重みは、辿りの重みを、RAMU の最後の手・通った危ない局面・分岐と相手の手ごとに分けて持って数えます (同じ手数で同じ局面に来た重みを足し合わせても混ざらない)。そのため辿りの行は `master walk` より多くなります。`--weight-floor` は分けた重みを同じ局面で足した重みで判定するので、止まる所は `master walk` と同じです。足した重みが下限以上の局面で下限未満に分かれた重みは、最初に通った危ない局面を忘れて足し合わせます (分かれ方が増え続けないようにするため。通ったかどうかは残すので危ない局面を通る重みの列は変わらず、危ない局面ごとの一覧からだけ抜ける)。
- 出口の局数と得点は、同じ局面の出口を 1 回だけ数えた和です。`black_below` は行の手順 (同じ局面に来た手順のうち 1 つ) で 10・20 手前の局面を決めます。

表は候補ごとに 1 行で、列は `name side override override_weight mean_black p10 p25 median p75 p90 ge50 ge100 le80 le0 draw tree6 tree3_5 tree1_2 single mean_kind unknown no_value own out rare tiny max own_lt20 own_lt30 exit_games exit_score branch_games branch_score danger_strong danger_listed danger_both danger_any black_below deviate deviate_median` です。
値 (`mean_black`・分位・`deviate_median`) は評価値、ほかの重みの列は割合 (0〜1)、`exit_score`・`branch_score` は RAMU の側の得点です。
`ge50`・`ge100` (先手 +50 以上・+100 以上に着く重み) と `black_below` は先手の候補だけ、`le80`・`le0` (+80 以下・0 以下に着く重み) は後手の候補だけに書き、他方は空です。
`own_lt20`・`own_lt30` は出口の局面までに指した手の数が 20・30 未満 (出口の局面で次に指す手が 20 手目・30 手目まで) の own の重み、`override_weight` は override の分岐の局面を通る重み (override の無い候補は空、報告では main の分岐に来る重み) です。

報告の局面の番号は全部の表で同じ数え方です: 何手目 = その局面で次に指す手の番号 (初期局面の手が 1)。先手番の局面は奇数、後手番の局面は偶数で、合わない行があればエラーで止まります。
報告は日本語で、RAMU が先手・後手の候補ごとに出口の値・値の確度・強い対局の実績と危ない局面を通る重み・分岐の後の相手の手の表、
候補ごとに最初に通る危ない局面の一覧 (何手目・通る重み・強い対局の局数と得点・判定 (両方・強い対局だけ・表だけ)・手順)、
締めまでに読みを足すと効く own の出口の一覧 (候補をまたいで同じ局面をまとめ、何手目・重み・候補・値・出所・受付・手順・SFEN) を書きます。手順は `master exit-report` と同じ漢字の棋譜です。
標準出力には候補ごとの行の数・中央値・危ない局面を通る重みと、局面の数・時間を出します。

計算量: 候補ごとに 2 回辿ります (1 回目で局面と手の行き来を集め、強い対局を数える局面と循環を決める)。2 回目の辿りの行は、分けた重みの数だけ増えます。強い対局の棋譜は 1 回だけ 1 行ずつ読み、辿った局面だけを数えます。
約 22 万行の元データ、86 MB のテキスト `.db` の頻度の定跡、1,900 万局面の `.ybb`、両者 R3800 以上が約 3.9 万局の棋譜で、候補 10 本 (先手 4・後手 6) が release build の 1 スレッドで約 50 秒・ピーク約 310 MB でした。

## `master compare`: 自前の定跡と外部定跡の突き合わせ

**`master compare` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master TSV` | 必須 | 自分の定跡の元データ |
| `--schema PATH` | — | 元データの語彙の検査に使う表のディレクトリ |
| `--opp-book PATH` | 必須 | 比較に使う外部定跡 (`.db` / `.ybb`)。テキスト定跡は手数を除いた SFEN 順に並べる |
| `--table TSV` | 必須 | 機械処理用の比較表の出力先 |
| `--markdown MD` | 必須 | 日本語の比較報告の出力先 |
| `--side b\|w\|both` | `both` | 自分の側 (`b` / `w` / `both`) |
| `--opp-book-diff CP` | `0` | 外部定跡の最善から許す点差（0 以上）。境界を含む。0 は同値の最善をすべて辿る |
| `--opp-book-best X` | `0.9` | 0 より大きく 1 より小さい仮の重み。同値の最善で等分し、残りは点差以内の他の手で等分する。他の対象手が無ければ最善に 100% |
| `--max-ply N` | `160` | 初期局面から辿る手数の上限 |
| `--weight-floor X` | `1e-5` | 小さい重みの枝を打ち切る下限（有限の非負数） |
| `--cont-max N` | `100` | 自分の定跡が切れた後、両者が外部定跡の最善で指し続ける手数の上限 |
| `--start-moves USI` | — | 初期局面からの合法な USI 手順。手数が `--max-ply` を超えるとエラー。指定部分は定跡と一致しなくてもよく、その先を重み 1 から比較する |
| `--opp-records PATH` | — | 強い対局の JSON Lines (`.gz` 可)。`master walk` と同じ形式 |
| `--records-min-rate X` | `3800.0` | 集計する対局の両者に適用するレートの下限（有限値）（`--opp-records` が必要） |
| `--records-max-ply N` | `200` | 1 局あたりに調べる手数の上限（`--opp-records` が必要） |

自分は元データの main、相手は外部定跡の最善、または最善から指定点差以内の手を指すとして、両側を辿ります。
`master walk` と違い、強い対局の頻度で相手の手を補いません。元データと外部定跡は読み取り専用です。

```sh
book_mine master compare --master moves.tsv --schema schema \
  --opp-book external.ybb --opp-book-diff 0 \
  --table compare.tsv --markdown compare.md \
  --opp-records games.jsonl.gz --records-min-rate 4100
```

重みは分岐に置いた仮定によるものです。実戦で来る確率や棋譜の頻度ではありません。
最善以外の候補も辿るときは `--opp-book-diff 30` などを指定します。
手数・重みで打ち切った行を、定跡が尽きた出口と区別して表示します。
同じ手数で同じ局面に合流した重みは足し合わせ、手順は代表の 1 本を残します。

評価値はすべてプラスが先手良しです。自前の値は最後に指した自分の手の元データの値で、
その手の番号・出所・`value_kind` (`tree:N` は木の伝播、`single` は 直接の読み、`unknown` は記録なし) を併記します。これは定跡が切れた局面そのものの読みではありません。
値が無い場合は空欄にし、0 で補いません。外部定跡の値も別のエンジンの尺度なので、差から手の優劣を決めないでください。

自分が先に定跡を出て、外部定跡が続く行を準備の線の候補として目立たせます。
続きは同値の最善のうち代表の 1 手で辿る参考手順であり、実戦の進行を保証しません。
続きの最後の値と止まった理由を併記し、手数上限や循環を外部定跡の末端と取り違えないようにします。
出口の値が互角でも、長い準備の安全性は判断できません。
強い対局の実績は出口と 10・20 手前の局面に着いた局数と自分の側の得点率です。
得点は勝ち 1・引き分け 0.5、同じ対局が同じ局面を繰り返しても 1 局と数えます。
レートの帯を一覧に記し、未指定・手前の局面が無い場合・該当 0 局を区別します。他者の実績は読みを確かめる手がかりです。

外部定跡は必要な局面をファイルから引き、元データはディスク上の索引を使います。
棋譜は 1 局ずつ読み、対象の出口と手前の局面だけを集計します。
入力と同じファイルや出力どうしを同じ場所に指定するとエラーにします。

## `master opp-book-diff`: 外部定跡と食い違う局面

**`master opp-book-diff` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 元データ |
| `--schema PATH` | — | 語彙の表 |
| `--opp-book PATH` | 必須 | 比べる外部定跡 (`.db` か `.ybb`)。辿りでも `master walk --opp-book` と同じく相手の手に使う |
| `--side b\|w\|both` | `both` | RAMU の側 |
| `--opp-freq PATH` | — | 辿り方 (`master walk` と同じ意味・既定) |
| `--min-games N` | `3` | 辿り方 (`master walk` と同じ意味・既定) |
| `--max-ply N` | `80` | 辿り方 (`master walk` と同じ意味・既定) |
| `--weight-floor X` | `1e-5` | これ未満の重みの局面で辿るのを止める（有限の非負数） |
| `--opp-book-diff CP` | `30` | 大きい定跡で最善の値から許す差の上限（0 以上） |
| `--opp-book-best X` | `0.9` | 最善手全体の重み（0〜1）。同値の最善手で等分し、残りを差の上限内の他の手で等分する。最善手しかなければ全体で 1 |
| `--opp-book-first` | off | 辿り方 (`master walk` と同じ意味・既定) |
| `--cont-max N` | `100` | 比べた局面から定跡が切れる所まで、と、そこからの外部定跡の続きを辿る手数の上限 |
| `--min-weight X` | `0.002` | 比べる局面の重みの下限（有限の非負数） |
| `--min-gap CP` | `80` | 差か逆向きの差がこれ以上の局面を出す（1 以上） |
| `--draw-value-black CP` | `-70` | 伝播の千日手の値 (`master audit` と同じ) |
| `--draw-value-white CP` | `70` | 伝播の千日手の値 (`master audit` と同じ) |
| `--threads N` | `0` | 伝播のスレッド数 (0 = 全コア) |
| `--opp-records PATH` | — | 強い対局の棋譜 (`master walk --opp-records` と同じ形)。比べた局面に着いた局数と得点の列を足す |
| `--records-min-rate X` | `3800.0` | 集計する対局の両者に適用するレートの下限（有限値）（`--opp-records` が必要） |
| `--records-max-ply N` | `130` | 1 局あたりに調べる手数の上限（`--opp-records` が必要） |
| `--exclude-queue PATH` | — | 既に積んだ木のキュー。`master walk --exclude-queue` と同じ照合 (根・`roots` と、`game` の最初の `depth+1` 手で通る局面) で、定跡が切れる所と同じ局面・同じ側の木の id を `queued` に出し、キューの行から除く（繰り返し可） |
| `--enqueue-out PATH` | — | 差が `--min-gap` 以上の局面から定跡が切れた所を根にした `tree enqueue --from` の行 (JSON Lines) |
| `--depth N` | `6` | キューに出力する木の段数（0〜20） |
| `--priority N` | `300` | キューの優先度の基準。順位（0 始まり、最大 99）を足して 1000000 を超えるとエラー。100 行以上出力する場合は基準を 999901 以下にする |
| `--tag VALUE` | `oppdiff` | id `<tag>_<根の手数>_<局面の hash 16 桁>_<b\|w>` の接頭辞（`[A-Za-z0-9_-]` の 1〜40 文字） |
| `--opp-n N` | `3` | 相手の手番で伸ばす上位の手の数（1〜8） |
| `--stop CP` | `300` | 展開を打ち切る評価値の絶対値（1〜30000） |
| `--rounds N` | `3` | 読み直しの回数（0〜10） |
| `--draw-black CP` | `-70` | 先手番で循環に入る手の値（−30000〜30000） |
| `--draw-white CP` | `70` | 後手番で循環に入る手の値（後手の利得、−30000〜30000） |
| `--table TSV` | — | 全行の表の出力先。`--table`・`--markdown`・`--enqueue-out` のいずれかが必要 |
| `--markdown MD` | — | 報告の出力先。`--table`・`--markdown`・`--enqueue-out` のいずれかが必要 |
| `--title VALUE` | 空文字列 | 報告の見出しの版の名前 |

`master walk` と同じ辿りで RAMU の手番に来る局面を集め、元データの main の伝播の値と、外部定跡 (`--opp-book`) のその局面の値を比べて、食い違う局面を表と報告にします。外部定跡の値は別のエンジン・別の物差しの値なので、手を決めるのには使わず、RAMU の読みで確かめる所の当たりにだけ使います。元データ・受付は書き換えません。

```sh
book_mine master opp-book-diff --master moves.tsv --schema schema \
  --opp-book big.ybb --opp-freq strong_games.db --opp-records games.jsonl.gz \
  [--exclude-queue targets.jsonl] --table diff.tsv --markdown diff.md --enqueue-out queue.jsonl
```

比べる局面と重み:

- 辿りは `master walk` と同じです (RAMU は元データの main、相手は `--opp-freq` の頻度か外部定跡の手)。対象は、RAMU の手番で元データに main がある局面のうち、重みが `--min-weight` 以上のものです。相手の手番に来る重みは混ぜません。
- 重みは、その局面を通る辿りの割合です。1 本の辿りで同じ局面に何度来ても (千日手の繰り返し) 1 回だけ数え、別の手数で来た辿りの重みは足します。止まり方 (`--weight-floor`・`--max-ply`) は walk と同じく、同じ手数・同じ局面の重みの合計で決めます。手順は最も少ない手数で最初に辿ったものです。

比べる値:

- 私たちの値は、元データ全体を `master audit --bridge-replies` と同じ計算で伝播した main の値です (同値の手の -1 の補正は audit と同じく戻します)。main の値が分からない局面と、外部定跡に無い局面は比べず、要約に数だけ出します。
- 外部定跡の値は、その局面の同じ手の値 (無ければ空) と、1 位の手 (同じ値なら定跡ファイルで先の手) とその値です。
- 差 `gap` = 私たちの値 − 外部定跡の同じ手の値 (外部定跡に main が無ければ 1 位の値) で、外部定跡が RAMU の側に悪いと見る量です。逆向きの差 `reverse` = 外部定跡の 1 位の値 − 私たちの値です。どちらかが `--min-gap` 以上の局面を出します。

定跡が切れる所: 比べた局面から、RAMU は元データの main、相手は外部定跡の 1 位 (無いか指せなければ元データの main) を指して進み、RAMU の手番で元データに無い局面に着いた所です (`cut_end=own`)。相手の手が無ければ `out`、局面が繰り返せば `cycle`、`--cont-max` 手で `max` です。`own` の局面からは、walk の `cont` と同じく外部定跡の 1 位を両者が指し続けた手順と、最後に引けた局面の 1 位の値を出します。

表の列は `side ply weight gap reverse main ours ours_black main_from main_kind ext_same ext_same_black ext_best ext_best_value ext_best_value_black cut_end cut_ply cut_key cut_moves cont cont_end_black queued n0 score0 key moves` です。`ply` は main が何手目か、値は手番の側 (RAMU) から見た値と、`_black` の付く列は評価値 です。`main_from` は audit の `eval` (直接の読み) か `propagated` (先の局面から伝播)、`main_kind` は元データの main の行の `value_kind` (`tree:N` は N 段の木) です。`cut_ply` は定跡が切れた局面で RAMU が指す手が何手目か、`cut_moves` は比べた局面からそこまでの手順です。`n0`・`score0` は `--opp-records` の対局がその局面に着いた局数と RAMU の側から見た得点です。手番ごとに、差と逆向きの差の大きい方の大きい順、同じなら重みの大きい順に並べます。

報告は RAMU の先手・後手ごとに「外部定跡の方が RAMU に悪い」(`gap`) と「外部定跡の 1 位の方が RAMU に良い」(`reverse`) の節に分け、それぞれ差の大きい順 (同じなら重みの大きい順) に、手数・重み (%)・差 (点)・手 (漢字)・値 (評価値、点)・定跡が切れる所・外部定跡の続き・受付・強い対局の局数・手順 (漢字の棋譜) を書きます。

キューの行は、`gap` が `--min-gap` 以上で定跡が切れた所 (`own`) のある局面から作ります。同じ根・同じ側は 1 行にまとめ (根の手数は最も小さい手数)、`game` に外部定跡の続きの最初の `depth+1` 手、`memo` にまとめた局面の手数・差・重みを入れます。並びと priority の順位は、まとめた局面のうち差の最も大きい局面 (同じなら重みの大きい局面) の差・重みの順です。`--exclude-queue` で受付に同じ根・同じ側の木がある所は積みません。

標準出力には手番ごとに、比べた局面の数と除いた数、差・逆向きの差が `--min-gap` 以上の局面の数と差の帯 (`--min-gap` から 100・150・200・300・500 で区切る) ごとの数、キューの行の数を出します。

計算量: 伝播は `master audit` と同じで、元データ全体の大きさで決まります。辿りは walk と同じ局面を通り、外部定跡は辿った局面ごとに 1 回だけファイルから引きます。辿った手に循環 (千日手で同じ辿りに 2 回来うる局面の組、手の向きの強連結成分) があれば、もう 1 回辿り、その成分の中だけで通った RAMU の手番の局面の組ごとに重みを分けて持ちます (成分を出た辿りは戻れないので、成分を出るときに組を空にする)。分ける組の数は循環の大きさで決まり、元データや定跡の大きさにはよりません。

## `borrow`: 大きい定跡の木を借りる

大きい定跡から、どの手を伸ばすかだけを借ります。値は自分のエンジンの読みで付け、大きい定跡の値は手を選ぶ当たりにだけ使います (登録する値には混ぜません)。読むべき出口が最初から全部分かるので、`tree serve` の並列を使い切って同時に読めます。

1. `borrow cut`: 根ごとに部分木を切り出し、読む局面 (出口と確認点) とキューの行を書く。
2. `tree enqueue --from <cut>/targets.jsonl` → `tree serve` で読む (同じ台帳を他の木と使い回せる)。
3. `borrow value`: 台帳の読みを部分木で根まで伝播し、元データに登録する行を作る。

### 切り出し

**`borrow cut` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--book PATH` | 必須 | 大きい定跡。テキスト `.db` か YaneuraOu のバイナリ定跡 `.ybb` (ファイル先頭で見分ける)。丸読みせず、ファイル上で二分探索して引く (`rshogi-book` の BookOnTheFly)。`.db` は `sfen` 行が手数を除いた SFEN のバイト順に並んでいる必要があり、並んでいなければ開くときに止まる (並べ替えた写しを渡す)。`.ybb` は並べ替え不要。count を持たず、depth は持つ版 (flags の bit0) と持たない版があるが、切り出しは値しか使わないので結果は `.db` と同じ。ファイルは読むだけ |
| `--roots PATH` | 必須 | 根の一覧 (JSON Lines)。1 行に `id` (`[A-Za-z0-9_-]` の 1〜64 文字)・`root` (`sfen ...` か `startpos moves ...`)・`own` (`b` / `w`、根の手番と同じ)。他の項目は読まないので、`tree` のキューの行もそのまま渡せる |
| `--out PATH` | 必須 | 出力先。まだ無い dir |
| `--own-diff CP` | `30` | 自分の手番: 大きい定跡の最善の値からこの差以内の手を伸ばす。`--master-exit follow` で元データにある局面は main を使うので、この差では選ばない（0 以上） |
| `--opp-diff CP` | `100` | 相手の手番で最善の値からこの差以内の手を伸ばす（0 以上）。`--opp-top` の対象手も伸ばす |
| `--opp-top N` | `2` | 相手の手番で `--opp-diff` の範囲外でも伸ばす上位の手の数 |
| `--max-plies N` | `20` | 根からの手数の上限。この手数の局面は出口 |
| `--max-positions N` | `20000` | 根ごとの局面数の上限。伸ばすとこれを超える局面は出口。`--shared` では、その根に割り当てた局面数の上限 (他の根に割り当てた共有局面は数えない)（1 以上） |
| `--check-every N` | `0` | 確認点の間隔。自分の手番の途中の局面を、自分の手のこの数おき (根を含む) に読む。0 で読まない |
| `--master PATH` | — | 定跡の元データの表。既定ではここにある局面 (根を除く) を出口にする。`--master-exit follow` では辿る手にも使う |
| `--master-exit VALUE` | `use` | `use`: 元データの値を使い、読まない (自分の手番は main、相手の手番は値の分かる手の 1 位。値は `master audit` と同じ伝播の値)。値が分からない局面は読む。`read`: 止めて読む。`follow`: 元データでも止めず、自分の手番は main、相手の手番は外部定跡の差・上位の規則で辿り、外部定跡に合法手が無ければ元データの main・alt を辿る (bench・record は使わない)。根にも適用する。自分の main の伝播の値が不明なら `use` と同じく `exit_master` で止めて読む。元データの手が外部定跡に無くても辿る（--master が必要） |
| `--cap-exit VALUE` | `read` | 局面数の上限で止めた局面を `read` は読む。`skip` は `exit_cap` のまま残し、`reads.tsv`・キュー・分け先から除く。`summary.tsv` と `cut.json` の `skipped_caps` に未完了件数を出す。手数の上限 (`exit_depth`) には影響しない |
| `--shared` | off | 同じ `own` の根をまとめて幅優先で辿り、局面ごとに 1 回だけ展開する。最短距離、同距離なら根 id の辞書順で局面とその出辺の担当を決める。手数・段数・確認点は担当の根から計算。根の入力順やスレッド数によらず出力は同じ。`own=b` と `own=w` は選ぶ手が異なるので別々に共有する |
| `--extra PATH` | — | 足す手 (TSV、見出しに `key`・`move`。他の列は読まない)。`borrow value` の `marks.tsv` をそのまま渡せる。どの根でも、部分木の途中の自分の手番の局面に着いたら足す |
| `--keep-exits PATH` | — | 残す出口の局面 (TSV、見出しに `key`。他の列は読まない。`reads.tsv` をそのまま渡せる)。切り出した部分木を、根からこの出口へ至る手順 1 本ずつに削る (下の「出口を選んで手順だけを残す」)。`--shared`・`--check-every 0`・`own` が同じ根だけで使う |
| `--tag VALUE` | `ext` | キューの行の id `<根の id>_<tag>_<b\|w>` に入れる名前。生成後の id は `--parts` 用の `<tag>_p<i>_<b\|w>` も含めて各 1〜64 文字。タグは空にできず、ASCII 英数字とハイフンのみ使用可（`_` は不可） |
| `--priority N` | `100` | キューの行の優先度（0〜1000000） |
| `--parts N` | — | 読む局面を複数の台に分けるときの、台ごとの速さの比 (カンマ区切り、各値は 1 以上)。局面ごとにどれか 1 つの分け先に入れて `parts/part-<i>.jsonl` に書く (下の出力) |
| `--skip-journal PATH` | — | `--parts` の分け先から、この台帳に読みのある局面を除く。serve が書いている台帳は複製して渡す（`--parts` が必要） |
| `--fingerprint VALUE` | — | `--skip-journal` の台帳で使う読みの条件の指紋 (台帳に条件が複数あるとき)（--skip-journal が必要） |

```bash
book_mine borrow cut --book big.db --roots roots.jsonl --out cut1 \
  [--own-diff 30] [--opp-diff 100] [--opp-top 2] [--max-plies 20] [--max-positions 20000] \
  [--cap-exit read|skip] [--shared] [--check-every 0] [--master moves.tsv [--master-exit use|read|follow]] [--extra marks.tsv] [--keep-exits exits.tsv] [--tag ext] [--priority 100] \
  [--parts 55,65,78 [--skip-journal journal-copy.jsonl [--fingerprint <指紋>]]]
```

切り出し方:

- 根から幅優先で伸ばし、同じ局面 (手数を除く key) は 1 つにまとめます (合流。先後反転の局面は別の局面)。局面の手数は最初に着いた (根から最短の) 手数です。
- 大きい定跡に合法な手が無い局面、手数の上限の局面、局面数の上限で伸ばせない局面、元データにある局面が出口です。非合法手は伸ばしません。
- `--check-every` が正のとき、伸ばした自分の手番の局面のうち、根からの自分の手の数がその倍数の局面を確認点として読みます。既定の 0 では出口だけが読みの対象です。
- 読む予定の出口・確認点が唯一の合法手を持つ場合は、その手を部分木に残し、読む対象を子へ移します。唯一手が続けば連続して移すため、この接続は手数・局面数の上限を超えることがあります。`--cap-exit skip` の未完了局面と、元データの値で止める出口は伸ばしません。宣言勝ちの可能性がある局面と、唯一手の直後に合法手が無くなる局面は親を読みます。`reads.tsv`・キュー・`--skip-journal` は移した先のキーを使います。この接続を含まない旧 cut は、`borrow cut` から作り直してください。
- `follow` の leaf (`exit_nobook`) は、選択規則で辿れる合法手が外部定跡にも元データにも無い局面です。leaf だけが必要なら `--cap-exit skip` と併用し、`exit_depth` は引き続き読むため `--max-plies` も十分大きくしてください。
- メモリは根 1 本の部分木の局面数と、読む局面の一覧に比例します。`--shared` では全根の局面・辺の和集合を保持します。重なる区間を根ごとに複製しませんが、大きな和集合を扱うときは局面数の上限を設けてください。

出口を選んで手順だけを残す (`--keep-exits`):

- 条件どおりに切り出した後、指定した出口ごとに、段が 1 つ小さい親 (複数あれば key・手の小さい方) を根まで辿った手順 1 本を残し、その外の手と局面を部分木から外します。出力は全部、削った後の部分木のものです。`--shared` では、出口を担当する根からの手順です。
- 一部の出口だけ読みがある (または値が決まっている) ときに、その出口へ至る手順だけを `borrow value` で値付けするために使います。`borrow value` に要る読みは残した出口の分だけです。
- 残した手順の途中の局面は、手順の手しか持ちません。相手の手番でも自分の手番でも、外した手の先の値は伝播に入らないので、局面の値は「残した手を指したときの値」です。手を替えられる側の別の手は、その局面を別に読んで元データに入れてください。
- 指定できるのは、部分木の中で手の出ていない局面 (出口) です。手の出ている局面 (途中の局面と、唯一の合法手で読む対象を子へ移した局面) と、部分木に無い局面は残せず、`keep_exits.tsv` (`key state`、state は `kept` / `inner` / `missing`) と標準出力の数で分かります。`--master-exit follow` では、元データにある局面は出口になったとき (main の値が不明、手数・局面数の上限) を除いて途中の局面になるので、元データにある出口を残すときは `use` で切り出します。
- `--shared` を付け、`own` が同じ根だけで使います。削った部分木は同じ局面でも根ごとに残る手が違い、登録は同じ局面の候補を 1 つの根のものに置き換えるので、局面が 1 つの部分木にだけ入る形でないと残した手順の手が登録で消えます。先手の根と後手の根は別々に切り出し、`borrow value` も別々に流します (後から流す方は、先に登録した手を元データの手として引き継ぎます)。
- 確認点 (`--check-every`) とは一緒に使えません (確認点は残した手順の外の手も候補にして印を付けるため)。`--extra` と一緒に使うと、足した後に手順の外として削った手があっても「足せなかった --extra の手」の数は出しません。
- 残す出口を担当しない根は出力から外します (`cut.json` の `roots` にも入れない)。`--shared` で同じ局面を根にした id は、その局面が残れば担当しない id も残ります。どの根にも無ければエラーです。`cut.json` の `kept_exits` に残した出口の数を書きます (この項目のある `cut.json` は、この指定を持たない版の `borrow value` では読めません)。

出力 (`--out`):

| ファイル | 内容 |
|---|---|
| `summary.tsv` | 根ごとの局面数・途中の局面・出口の種類ごとの数・確認点・読む局面の数。`skipped_caps` は上限で止めて読まない未完了の局面数。`--shared` では担当する局面のみ集計。読む前の見積もりに使う (標準出力にも出す) |
| `nodes.tsv` | `id key ply level side turn kind read`。`turn` は `own` / `opp`、`kind` は `inner` / `exit_nobook` / `exit_depth` / `exit_cap` / `exit_master`、`read` は読む局面なら 1 |
| `edges.tsv` | `id key move child book_value origin`。`book_value` は大きい定跡の値 (手番の側から)、`origin` は `book` / `extra` / `master`。`master` の `book_value` は空。`--shared` では子局面が同じ `own` の別 id に属することがある |
| `reads.tsv` | 読む局面 (根をまたいで重複を除く) の `key ply` |
| `targets.jsonl` | `tree enqueue --from` に渡すキューの行。根ごと・手番ごとに 1 行で、段 0 (`depth: 0`) と `roots` に読む局面すべてを持つ |
| `parts/part-<i>.jsonl` | `--parts` のときだけ。`i` 番目の台に `tree enqueue --from` で渡すキューの行 (段 0、手番ごとに 1 行、id `<tag>_p<i>_<b\|w>`)。根をまたいで重複を除いた読む局面を、根の順 (根の中は局面の文字列順) に初めて出た順で、(割り当て済みの数 + 1) / 速さ が一番小さい分け先 (同じなら番号の小さい方) に入れる。どの局面も 1 つの分け先だけに入るので、別々の台帳を持つ台で同じ局面を 2 回読まない。行の `own` は局面の手番 (段 0 なので読みには影響しない)。`targets.jsonl` とは id が違うので、どちらか一方だけを積む。速さの比や `--skip-journal` の台帳を変えると分け先の 1 局面目が変わり得るので、切り直すときは `--tag` を変える |
| `cut.json` | 大きい定跡の名前・大きさ・SHA-256、条件、根の一覧、上限で止めて読まない未完了件数 `skipped_caps` (`borrow value` が読む)。`--keep-exits` のときは残した出口の数 `kept_exits` |
| `keep_exits.tsv` | `--keep-exits` のときだけ。指定した局面ごとの `key state` (`kept` は残した出口、`inner` は手の出ている局面、`missing` は部分木に無い局面) |

`--shared` の `targets.jsonl` は局面の担当 id ごとの行です。同じ局面を根にした id が複数ある場合、辞書順で後の id は担当局面を持たず、キューの行が無いことがあります。`borrow value` は共有辺を同じ `own` のグラフとしてまとめて 1 回伝播し、各根の結果を報告します。

同じ入力なら同じ出力になります。読む局面の組を変えて (条件や `--extra` を変えて) 切り直したときは `--tag` を変えてください。キューは id ごとに `root` を固定するので、同じ id で組が変わると拒否されることがあります。

### 読み

`tree serve` は段数 0・延長なしの行では通常、根（`root` と `roots`）だけを読みます。唯一手の規則が当てはまる局面では、その手を伸ばして先を辿ります。既定では条件を問わず、他の木や別の切り出しの読みも同じ台帳で使い回します。特定条件の読みだけが必要な木では `opts.require_condition:true` を指定し、MultiPV・nodes も指定できます (例: `--nodes 1000000000 --multipv 3 --hash 1024`、`DrawValueBlack=-70` / `DrawValueWhite=70`)。重要な分岐を深く読むには、常駐時にたとえば `--workers 1 --threads 30 --nodes 10000000000 --multipv 5 --hash 4096 --trace-dir /path/to/traces` (Hash も指紋に入るので明示する) を指定できます。完了した読みは台帳に、探索中の info 行は trace に記録されます。標準の読みと分ける手順は「常駐」の節の `--threads` の説明を見てください。

```bash
receipt=$(book_mine tree enqueue --state "$STATE" --from cut1/targets.jsonl)
book_mine tree wait --state "$STATE" --receipt "$receipt"
```

serve の 1 周ごとの処理 (0.1 秒ごと) は、前の周から読みが来ていない木ではまだ読んでいない局面の数に比例します。`progress.json` の集計 (1 秒に 1 回まで) は、終わっていない木の局面数に比例します (2 万局面で数 ms)。

### 値付けと登録

**`borrow value` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--cut PATH` | 必須 | `borrow cut` の出力先 |
| `--journal PATH` | 必須 | 読みの台帳 (tree serve の journal。serve が書いている間は複製を渡す) |
| `--fingerprint VALUE` | — | 台帳の読み条件の指紋。省略時は台帳内の唯一の条件 |
| `--master PATH` | 必須 | 定跡の元データの表 (TSV) |
| `--schema PATH` | — | 語彙と読み条件の表を置いたディレクトリ |
| `--out PATH` | 必須 | 結果の出力先 (まだ無い dir) |
| `--since VALUE` | 必須 | 足す行の since 列。空文字列・空白だけの値・タブ・改行は不可 |
| `--note VALUE` | 空文字列 | 足す行の note 列の末尾に付ける文（タブ・改行不可） |
| `--alt-gap CP` | `40` | main からこの値未満の差の手を alt にする（0 以上） |
| `--replace-curated` | off | curated の行がある局面でも、main の source が置き換えてよいものなら main を伝播後の 1 位に替える |
| `--line CP` | `40` | 確認点で、候補の外の手が候補の最善よりこの値以上良ければ印を付ける。登録後の点検の線も兼ねる（1 以上） |
| `--mark-all` | off | 確認点で、候補の外の手があれば `--line` によらず一番良い手に印を付ける (足して伸ばす手を集めるとき) |
| `--draw-value-black CP` | `-70` | 先手を自分として解くときの千日手の値 (対局の DrawValueBlack に揃える) |
| `--draw-value-white CP` | `70` | 後手を自分として解くときの千日手の値 (対局の DrawValueWhite に揃える) |
| `--direct-lookup` | off | FlippedBook=false の定跡として、反転した向きの値の食い違いでは止めない |
| `--apply` | off | 元データを書き換える。省くと出力先に結果を書くだけ |

```bash
book_mine borrow value --cut cut1 --journal journal-copy.jsonl --master moves.tsv \
  --out value1 --since 20261101-ext [--note "..."] [--alt-gap 40] [--replace-curated] [--line 40] [--mark-all] \
  [--draw-value-black -70] [--draw-value-white 70] [--direct-lookup] [--fingerprint <指紋>] [--apply]
```

台帳は共有 lock で読むので、serve が書いている台帳は複製して渡します。複数条件がある場合、`--fingerprint` の指定があればその条件だけを使い、指定がなければ局面ごとに 有効なノード数が最大、PV 行数最多、指紋の文字列最小の順で選びます。台帳からは読む局面の読みだけを残します (他の局面も行の検査と重複の矛盾の検査はする)。読む局面のどれかの読みが台帳に無ければ、何も書かずに止まります (足りない数と例を出す)。読む局面が 1 つも無ければ台帳は読みません。

伝播:

- 部分木を `.db` にして `book_backprop --merge replace` と同じ後退解析で解きます。切り出しと同じく、先後反転した局面へは辺を張りません。先手を自分として解く回は `--draw-value-black`、後手は `--draw-value-white` を千日手の値にします (部分木の中の循環)。
- `--cap-exit skip` の未完了局面と、部分木の辺や出口の MultiPV の手でそこへ至る全局面は、値を確定せず登録を保留します (`values.tsv` には手の行が無く、該当する根の最善手・値は空)。未展開の応手を無視して良い値を登録することを避けるためです。未完了局面に至らない枝は通常どおり伝播・登録できます。全根の値が必要なら上限を増やして切り直してください。
- 出口の手は読みの MultiPV の手と値です。0 行の読みは `bestmove resign` なら −30000、宣言勝ちなら勝ちの値です。唯一手から接続した子の終局値は `tree` に揃え、resign と評価値のない win は 0、評価値のある win はその値を使います。それ以外では `tree` の値 (model の伝播) は resign の葉を 0 にするので、詰みの絡む根では `borrow` と `tree` の 1 位が食い違うことがあります。読みの手が部分木の局面に着けば、その局面の値が伝わります。元データの値を使う出口は、その値だけを持ちます。
- 途中の局面の手は部分木の手だけです。確認点の読みは値に混ぜません。
- 同じ値の手は、`book_backprop` の同値手の補正 (勝ちは出口へ短く届く手を残し、遠回りの手を 1 下げる) を受けます。

`--direct-lookup` (既定は off) は `FlippedBook=false` で直接の key だけを引く前提で、元データの値取得・全体の伝播・登録前後の点検を行い、反転キーで合流した向きの値の食い違いや保証の破れでは止めません (`master rejoin` / `master cycles` の `--direct-lookup` と同じ)。保存されている向きの保証は引き続き検査します。

全体の伝播: 根ごとに解いた後、両手番の登録候補を元データに仮に入れ、`master audit` と同じ規則で伝播し直した値を登録する値にします。置き換え可能な控えの手も、登録候補にあれば仮の伝播に含めます。main・alt・bench はこの値で選び、既存の bench・record は元データでの役割を保ちます。

- 根ごとの伝播では、相手の手番の局面は大きい定跡から借りた手しか持たないので、値は木の持ち主に甘くなります。同じ局面を別の根が自分の手番として読んでいれば、その読みの手 (大きい定跡で低く見られて切り出しで外れた手など) が全体の伝播で入ります。元データに前からある局面の手も入ります。
- 根ごとの 1 位を main にすると、登録後の `master audit` (元データ全体の伝播) で main が 1 位から負けることがあります。全体の値で選ぶので、点検と同じ値で main が決まります。
- 値の替わった手は、何段先の値かが決まらないので `value_kind` を `unknown` にします。`cond` は、その局面の全候補が台帳の条件だけで決まると確かめられたときだけ残し、そうでなければ `unknown` にします。
- main を替えてよくない局面 (curated の局面や、置き換えてよい出所でない main) は main を保ち、全体の値の 1 位を食い違いとして `conflicts.tsv` に出します。全体の 1 位が必ず main になるわけではありません。
- 元データに前からある手が木の手より良い局面では、main は木の手のまま選びます (別の条件の読みの値と混ぜて自動で決めない)。登録後の点検の表に出ます。
- `conflicts.tsv` の値は全体の伝播の値です。`values.tsv` と `roots.tsv` は根ごとの伝播の値のままです。全体の伝播で替わった手と、1 位が替わった局面の数を標準出力に出します。

確認点の印: 確認点の読みで、部分木の候補の外の手の値が、候補の伝播後の最善より `--line` 以上良ければ印を付けます (印は 1 局面に 1 手で、候補の外の手のうち読みの値が一番良い手)。`--mark-all` を付けると、候補の外の手があれば差によらず印を付けます (伸ばして値を確かめる手を集めるとき。`--line` は登録後の点検の線としてだけ使う)。印の付いた局面は登録しないので、`--mark-all` と `--apply` を一緒に使うと登録する局面が大きく減ります。`master audit` の反駁の点検と同様に、伸ばしていない手が伝播後の候補を上回る局面を調べます。印の付いた局面は、どの根から着いても登録せず、`marks.tsv` に出します。その手を足して伸ばし直すときは、`--extra value1/marks.tsv` を付けて新しい `--tag` で切り直し、足りない局面を読ませてから値付けをやり直します。

`--schema <dir>` で語彙と読み条件の名前を指定できます。台帳の条件名は指紋から決め、schema があれば対応する条件名、なければ先頭 8 文字です。対応する条件名がなければエラーです。

`nodes` は自身の読みがあればそのノード上限です。読みが無い途中の局面は、両手番とも根を合流した後の最善手を辿り、子の上限を再帰的に使います。その手の先に由来する読みが無い場合だけ他の子から到達できる読みの最大値を使います。この計算では、record と既存の bench に加え、新たに bench として登録する手も除きます。由来となる読みが無い場合だけ 0 とします。`cond` は登録する手ごとに決めます。依存する読みが複数条件にまたがる場合は `unknown` とします。その手の行き先から辿る全候補の値の由来を確かめ、台帳の条件だけで決まると確認できた手に条件名を付けます。元データの出口を使う場合は、出口の行の cond と、元データ内で値を伝播した先の条件も同じ名前だと確認できることが必要です。確認できない出口に依存する手は `unknown` にします。同じ部分木でも、その出口に依存しない手には台帳の条件名を付けられます。最善手の選択や同値補正も候補の値に依存するため、行き先の全候補を保守的に検査します。依存先に循環がある手は、他の部分木に台帳の読みがあっても `unknown` です。循環だけの部分木も `unknown` になります。

value_kind は後退解析のグラフで子局面への辺を持つ手なら `tree:K`、辺がなく読みの値を使う手なら `single` です。K は行き先の局面の残り段数 + 1 (`max_plies − 行き先の level + 1`)。出口の読みの手も部分木へ合流する場合は tree になります。K は切り出しの残り段数の目安であり、循環の長さや最善手順の長さではありません。

登録の規則は `tree register` と同じです (`--alt-gap`、`--replace-curated`、読み由来でない main は替えずに食い違いを一覧に出す、`record` の手は足さない)。違いは次のとおりです。

- 部分木の両手番の局面を、手番側から見た値で登録します。最高値の手を main にし、差が `--alt-gap` 未満なら alt、
  それ以上なら bench にします。元データで止めた出口と印の付いた局面を除きます。
  同じ局面を別の根が自分の手番として持つ場合は、その根の候補を使います。
- 借用した main・alt は通常の伝播・再合流の分析・定跡の書き出しに入ります。相手の bench も伝播に含めるときは
  `master audit --opp-bench` または `master rejoin --opp-bench` を使います。標準出力には、相手の手番で
  追加・更新した局面数と手の数を出します。
- 足す行は `source=ext`、`lineage=book:<大きい定跡のファイル名>@<内容の sha256 の先頭 8 文字>`、`nodes` は台帳の読みのノード数です。schema を省くと `ext` の行は読み由来として、後の `tree register` / `borrow value` で main を替え、`evals` を更新してよい行に数えます。
- 同じ局面が複数の根にあるときは、その局面から先の手数の余り (`--max-plies` − 段) の大きい根を使います。

`--apply` の前に、登録後の元データを `master audit` と同じ伝播に通し (通らなければ止まる)、点検の数 (main が 1 位から `--line` 以上負ける局面) の前後を出します。`--apply` を省くと元データは変えません。

出力 (`--out`、まだ無い dir):

| ファイル | 内容 |
|---|---|
| `roots.tsv` | 根ごとの伝播後の 1 位・2 位とその値、 1 位の値、印の数。`tree` の木の 1 位と比べるときに使う |
| `values.tsv` | 全局面の手の伝播後の値。`id key ply level side turn kind move value value_black expanded book_value` (`value` は手番の側、`value_black` は評価値、`expanded` は部分木の手なら 1) |
| `marks.tsv` | 印。`id key ply side move cp best best_value gap` |
| `conflicts.tsv` | 食い違いの一覧 (`tree register` の `tree` までの列と同じで、最後の列は根の id。元の main の値が上なので残す判定はしない) |

注意:

- 相手の手も部分木の手だけで見るので、部分木の外の相手の手で戻る循環 (先手の千日手) は、この伝播では見つかりません (`master audit` と同じ)。
- 元データの局面で止めた出口の値は、`value` を実行したときの元データから求めます。切り出しの後に元データが変わり、値が分からなくなった局面があれば止まります。

## `master line-db`: 注目の線を辿る定跡

**`master line-db` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 13 列の元データ TSV |
| `--moves VALUE` | 必須 | 初期局面から根までの USI の手順。初期局面を根にするなら空文字列。非合法手や局面の繰り返しはエラー |
| `--tree-out PATH` | 必須 | `tree serve --out-root` のディレクトリ。再帰的に木を探す（複数指定可） |
| `--out PATH` | 必須 | 出力する `.db` のファイル名 (接頭辞ではない) |
| `--schema PATH` | — | 他の master コマンドと同じ語彙・読み条件の表。指定時は source・cond・lineage の語彙も検査 |
| `--draw-value-black CP` | `-70` | 先手を自分として解くときの千日手の値 (手番側から) |
| `--draw-value-white CP` | `70` | 後手を自分として解くときの千日手の値 (手番側から) |
| `--force` | off | 既存の出力を置き換える。入力と同じファイルへの出力は許可しない |

```bash
book_mine master line-db --master moves.tsv \
  --moves "7g7f 3c3d 2g2f" \
  --tree-out tree-out-a tree-out-b --out line.db
```

初期局面から根までの手順を指定し、根から到達する元データと完了した木を合わせた
YaneuraOu 形式の `.db` を作ります。ビュアーで注目の線を辿るための資料です。
元データと木は書き換えません。

根より前の各局面には、指定した手順の 1 手だけを入れます。根以降では元データの
`main` と `alt` を辿り、`record` と `bench` は入れません。読みの値は `evals` の先頭
(手番側からの整数値。空なら仮の値 0)、採択数は `main` が 2、`alt` が 1 です。
木から入れた手は `tree.db` の値・採択数をそのまま使います。

`STATUS` の先頭の語が `DONE` の木について、`d0.jsonl` の最初の行の `key` を根として
索引化します。根以降の局面と、採用したどの手の行き先の局面も対象にし、その局面を根にした
木の `tree.db` を全て合わせます。木の内部にしかない局面や手の先からも元データと別の木を
辿り続けます。同じ局面の同じ手は元データを優先し、元データに無ければ `tree.db` の
更新時刻が新しい木を使います。同時刻ならディレクトリのパスが辞書順で後の木を使います。
局面は書かれたままの盤面キーで引きます (先後反転した局面では元データと木を探しません)。
根より前の局面と同じ局面が木にあっても、その局面の他の手の先は辿りません。

非合法手・`none` などの使えない手を除き、全体を既存の `book_backprop --merge replace`
と同じ関数で伝播して書き出します。根までの手順にも伝播後の値が付きます。
標準出力は `局面数`、`手の数`、使用した木のディレクトリ (`木`)、根の各手の
伝播値 (`根<TAB>USI<TAB>値`) です。

木ごとの DONE 判定と根の読み取りは 1 回で、`tree.db` は必要になった木だけ 1 行ずつ読みます。
元データは一時ファイルに固定数のハッシュバケットで索引化し、必要な局面の行だけを読みます。
組み合わせる定跡のグラフをメモリに保持するため、メモリ使用量は採用した局面・手の数に比例します。
一時ファイルには元データの索引と伝播前後の定跡を置くので、一時ディレクトリの空き容量を確保してください。

## `master kif-tree` で出口を絞った変化つき KIF を書き出す

**`master kif-tree` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--db PATH` | 必須 | 手数を除いた SFEN のバイト順で昇順に並んだ YaneuraOu DB2016 形式の定跡 |
| `--moves VALUE` | 必須 | 初期局面から根までの USI 手順。初期局面を根にするなら空文字列 |
| `--own VALUE` | 必須 | 自分の側を先手 `b` または後手 `w` で指定 |
| `--exit-at-least N` | 必須 | 自分の側から見た出口の値の下限。負の値も指定可 |
| `--include-unexpanded-replies` | off | 行き先に定跡手が無い相手の候補手も出口に含める |
| `--max-nodes N` | `2000` | 書き出すノード数の上限 |
| `--out PATH` | 必須 | 出力ファイル名。UTF-8 で書き出す。`.kif` を Shift-JIS とみなすソフトがあるため、拡張子は `.kifu` を推奨 |
| `--force` | off | 既存の出力を置き換える。入力と同じファイルは指定不可 |

```bash
book_mine master kif-tree --db line.db --moves "7g7f 3c3d 2g2f" \
  --own b --exit-at-least 200 --out lines.kifu
```

`master line-db` などの YaneuraOu 形式の定跡から、指定した値以上の出口に着く線を
UTF-8 の KIF に書き出します。この例では+200 以上の出口を残します。

テキスト定跡は `BookOnTheFly` を使ってファイル上で二分探索し、辿る局面の候補手を読みます。
起動時の抜き取り検査で逆順を見つけた場合はエラーにします。局所的な逆順は検査を通過する場合が
あるため、各 `sfen` 行とその候補手をひとまとまりにして、手数を除いた SFEN のバイト順で並べてください。

根までは指定した一本道を書きます。途中で同じ局面に戻る手順や、指定手の評価値が
DB に無い場合はエラーになります。

根以降は、自分の手番では DB の 1 位だけを辿り、その手の行き先に定跡手が無ければその手で線を終えます。
相手の手番では、行き先に定跡手がある手だけを辿ります。どの候補手も行き先に定跡手が無ければ、
直前に指した自分の手で線を終えます。相手番の根で直前の自分の手も無い場合は、出口が 0 件となり、
KIF には根までの手順だけを書きます。`--include-unexpanded-replies` を指定すると、行き先に定跡手が無い
相手の候補手も指し、その手で線を終えます。
各局面では手番側から見た値の降順に辿り、同値なら USI の辞書順です。
同じ局面に同じ USI の手が複数ある場合は、手番側から見た値が最も高い行を採用します。
局面は手数を除いた SFEN で照合します。根までの局面と展開する局面を訪問済みとして扱い、
合流や循環で既に訪問済みの局面に着く手は、その枝ごと外します。

出口の値には、線の最後に指した手の値を使います。
`--own w` では評価値が下限の符号を反転した値以下なら、その線を残します。
別の手順で同じ出口に着く場合も、それぞれの手順で値が条件を満たせば残します。
絞り込み後に残った手のうち、局面の手番側にとって最善の手を本譜側に置き、他の手を
`変化：N手` の節に書きます。同じ分岐点に後続の候補手が残る手は、変化の節の中でも行末に
`+` を付けます。各手の後に `**評価値=`、線の最後の手の後に `*出口 <値>` を付けます。
該当する出口が 0 件なら根までの手順を出力します。

研究ノートと同じく、初期局面を 1 ノードとし、根までの手も含めて書き出す手 1 手につき
1 ノードを足します。複数の線で共通する手は 1 回だけ数えます。ノード数が `--max-nodes` を
超える場合や、初期局面からの最長手順が 1024 手を超える場合は、実際のノード数と最長手数を
示して書き出し前に止まります。
標準出力には残した線の数、自分の側から見た出口の各値以上の線の数、書いた手の数、
初期局面を含むノード数、最長手数を表示します。

## `master slice` で注目の線を JSON に書き出す

**`master slice` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--master PATH` | 必須 | 13 列の元データ TSV |
| `--schema PATH` | 必須 | 条件・出所・来歴の語彙表のディレクトリ |
| `--master-name VALUE` | 必須 | 元データの版名 |
| `--moves VALUE` | 必須 | 平手から根までの USI 手順。平手を根にするには空文字列 |
| `--tree-out PATH` | 必須 | DONE の木を再帰的に探すディレクトリ。複数指定可 |
| `--own VALUE` | 必須 | 自分の側。先手は `b`、後手は `w` |
| `--exit-at-least N` | — | 自分の側から見た出口の下限。欠測の出口は下限を指定したときだけ除く（絞り込みなし） |
| `--include-unexpanded-replies` | off | 定跡手のない局面に着く相手の応手も出口にする |
| `--draw-value-black CP` | `-70` | 伝播に使う先手用・後手用の千日手値（手番側から） |
| `--draw-value-white CP` | `70` | 伝播に使う先手用・後手用の千日手値（手番側から） |
| `--max-nodes N` | `2000` | 研究ノートに取り込むノード数の上限 |
| `--out PATH` | 必須 | UTF-8 JSON の出力先 |
| `--force` | off | 既存の出力の置換を許す。入力との重複は不可 |

```sh
book_mine master slice --master moves.tsv --schema schema --master-name book-v1 \
  --moves "7g7f 3c3d 2g2f" --tree-out trees --own b \
  --exit-at-least 200 --out slice.json
```

研究ノートで候補手を比較するために、注目する線、その周囲の候補手、評価の条件と出所を
1 ファイルにまとめます。標準出力には取り込むノード数、局面数、手の数、出口数、指せない手の数、
使った木の数、ファイルのバイト数、根の全候補の伝播値、内容の SHA-256 を表示します。
標準エラーには索引、組み立て、伝播、木の辿り、候補手の注釈、JSON の直列化・保存の所要秒数を表示します。

### 上限

`master kif-tree` と同じく、平手の初期局面を 1 ノードとし、根までの指定手と
根から取り込む木の辺を 1 手につき 1 ノードと数えます。共通の手順は 1 回だけ数えます。
候補として載せるだけの手と、合流で外した手は数に含めません。
初期局面からの最長手順は 1024 手までです。どちらの上限もちょうどなら書き出せます。
超えた場合はノード数・最長手数とそれぞれの上限を表示し、ファイルを書き出しません。
標準出力のバイト数にはインデントと末尾の改行を含みます。

### 線と候補手

根までは指定手のみ、根からは自分の手番では伝播後の 1 位、相手の手番では行き先に定跡手が
ある候補手を辿ります。同値なら USI 辞書順で、欠測は数値のある手の後です。
展開済みの局面への合流と循環は枝ごと外します。同じ出口に異なる手順で到達できる場合は
手順ごとに残します。下限を指定すると、根から先は条件を満たす線だけを残します。根までの指定手は常に残します。
後手なら評価値が下限の符号を反転した値以下の出口が該当します。

各局面には、根までの指定手、または `line-db` と同じ元データの main・alt と木の候補手を
載せます。辿らなかった候補手も含みます。手に値があれば元データを優先し、木同士の競合は
`line-db` と同じ規則で解決します。元データの評価列が空なら木の値を使い、どちらにも
値がない手は伝播から除いて生の値・伝播値をともに `null` にします。

### JSON の読み方

| 鍵 | 内容 |
| --- | --- |
| `content_sha256` | ファイル全体の内容のハッシュ。最初の鍵 |
| `format` / `version` | `rshogi-book-slice` / 数値の `1` |
| `header.master` | 版の名前と入力 TSV 全体の SHA-256 |
| `header.trees` | 組み立てに使った木の ID、木のディレクトリの相対パス（区切りは `/`）、`--tree-out` の指定順（0 始まり）、`tree.db` の SHA-256。ID は指定順・相対パス順で 0 から付ける |
| `header.conditions_sha256` / `draw` | `conditions.tsv` 全体の SHA-256 と、千日手値の引数 |
| `header.start_sfen` / `root_moves` / `root_key` | 平手の 4 欄 SFEN、根までの USI 配列、手数を除いた根の SFEN |
| `header.rules` / `written_at` | 自分の側・出口の下限・未展開の応手の扱い・ノード数の上限 `max_nodes` と、UTC の RFC 3339 時刻 |
| `sources` / `conditions` | 切り出した手に対応する出所の説明と条件の詳細。名前と詳細の形式は `master export` の注釈と共通 |
| `positions` | 手数を除いた SFEN を鍵とする局面表。各局面に `ply`、`rows_sha256`、USI を鍵とする `moves` がある |
| `exits` | 根から出口の手を含む USI 配列 `path` の辞書順。各出口に手の直前の `key`、`move`、`value_black`、`value_kind`、指した側 `mover` と終了理由 `reason` がある |
| `errors` | 組み立て時に除いた指せない手の局面 `key`、入力の手 `move` と理由 `message` |

`ply` は全 role の元データの最小手数です。手数がなければ根を 0 とした到達手数、
根より前は平手を 0 とした手数を使います。出口を指した後の局面にも候補手がなければ
空の `moves` を書きます。

研究ノートには平手から、各局面の `moves` のうち整数の `line_rank` が付いた手を順に取り込みます。
根までの指定手は `0` です。根から先は、残した手のうち手番側の最善手が `0`（本譜）、
`1` 以降が `kif-tree` と同じ順の変化です。出口の手にも順位が付きます。
候補だけの手と合流で外した手には、この欄がありません。
`line_rank` の付いた手を持つ局面には 1 回だけ着きます。出口の局面 (この欄の付いた手が無い局面) には、別の手順から何度も着くことがあります。

手の `origin` は元データなら `master`、木なら `tree`、根までの指定手なら `root_path` です。
木の手は `tree` 欄で木の ID を示します。`value_black` は伝播後、`raw_black` は伝播前
（元データの最初の評価値または木の値）で、ともに評価値です。
元データに候補行があれば、その `role`、`source`、`nodes`、`cond`、`value_kind`、
配列の `lineage`、`tier`、`since`、`note` と、全評価値を配列 `evals_black` を載せます。
木の手の `value_kind` は単独の読みなら `single`、深さが分かる伝播値なら `tree:<段>`、判定できなければ `unknown` です。
同じ手に複数の木の値があれば、値がある候補のうち `tree.db` の更新時刻が新しい木を採ります。同時刻ならディレクトリのパス順で後の木を採ります。

根までの指定手も、元データの候補行の最初の評価値、次に木の既知の値を使います。
どちらにも値がない場合、`raw_black` は `null` です。候補行自体がなければ、続きに既知の値があるときだけ
`value_black` にその伝播値を載せます。候補行があって評価列が空なら、その手の `value_black` も `null` です。

出口の理由は、自分の 1 位の手で定跡手のない局面に着いた場合が `own_leaf`、
相手の全候補が未展開で直前の自分の手で終わった場合が `opponent_no_continuation`、
未展開の相手の手を指して終わった場合が `unexpanded_reply` です。
根の直前の指定手で終わる場合、`path` は空配列です。

### ハッシュの検証

入力内容・木の更新時刻・引数が同じなら手順と候補の順序は再現できます。
`header.written_at` もハッシュの対象なので、実行時刻が変わると `content_sha256` は変わります。

- `content_sha256` は最初の鍵の値の 64 桁を ASCII の `0` 64 個に置き換えたファイル全体の
  SHA-256 です。検証は JSON を再整形せず、生の UTF-8 バイト列（2 空白インデント、末尾 LF）で行います。
- `rows_sha256` は、その局面の元 TSV のすべての行（bench・record も含む）から改行だけを除き、
  UTF-8 バイト順にソートし、行間に LF を 1 個挟んで連結したバイト列の SHA-256 です。
  最後の行の後には LF を付けません。行がなければ `null` です。

## `master app-import` で研究ノートの読みを取り込む

**`master app-import` のオプション**

| オプション | デフォルト | 説明 |
|---|---|---|
| `--export PATH` | 必須 | 記録つきの研究ノート JSON |
| `--master PATH` | 必須 | 定跡の元データ moves.tsv |
| `--schema PATH` | 必須 | 条件・出所・来歴の表を置いたディレクトリ |
| `--slice PATH` | — | 研究ノートの基になった切り出し JSON |
| `--app-journal PATH` | 必須 | アプリの読みを追記する専用の台帳 |
| `--out PATH` | 必須 | 登録用の木と報告の出力先 |
| `--force` | off | 既存の出力を置き換える |
| `--min-nodes N` | `100000000` | 読みを採用する有効ノード数の下限 |
| `--exclude-short` | off | 人の承認がない下限未満の局面の読みを除く |
| `--accept-drift` | off | 触った局面の版のずれ・比較不能を承認する |
| `--tree-own VALUE` | — | 木で読む側（受付行がある場合に必須）（b・w・bw） |

### 記録つきの書き出し `ramu-study-book-export` 版 1 (ramu-shogi → rshogi `book_mine master app-import`)

ramu-shogi の研究ノートが書き出し、rshogi の `book_mine master app-import` が読む 1 ファイルの JSON（UTF-8）です。
手は USI（`7g7f`、`P*5e`、`2b8h+`）で表し、パスは `"pass"` と書きます。

```jsonc
{
  "format": "ramu-study-book-export",
  "version": 1,
  "exported_at": "2026-12-02T03:04:05.000Z",        // ISO 8601 (UTC)
  "app": { "name": "ramu-shogi", "version": "<アプリの版の文字列>", "platform": "web" | "desktop" },
  "study": { "id": "<研究ノートの id>", "title": "<表題>" },
  "book_slice_sha256": "<64 桁 hex>" | null,         // 研究ノートの meta.bookSlice (切り出しの content_sha256)。切り出しから始めていなければ null
  "start_sfen": "sfen <盤> <手番> <持駒> <手数>",    // 研究ノートの開始局面 (手数つき)。平手でも sfen で書く
  "options": {
    "exclude_pass_lines": true,                       // パスを含む線を除いたか
    "min_nodes": 100000000                            // アプリで選んだ読みの下限 (確認の目安。合流の判定は --min-nodes)
  },
  "nodes": [                                          // 研究ノートの木。親が子より先に来る順 (根が最初)
    { "id": "<node id>", "parent": null, "move": null, "imported": null, "imported_score": null, "comment": null }, // 根 (開始局面)
    { "id": "<node id>", "parent": "<親の id>", "move": "7g7f",
      "imported": "book" | null,                    // 研究ノートの手の source.kind。"book" は定跡の切り出しから取り込んだ手
      "imported_score": { "cp": 81 } | { "mate": 7 } | null,   // source.score。合流では読みとして数えない (報告に載せるだけ)
      "comment": "<コメント>" | null }
  ],
  "readings": [                                       // 読みの記録。記録の設定が ON のときに、読み 1 回ごとに残した最後の結果
    {
      "node": "<node id>",                            // この手を指した後の局面を読んだ (根なら開始局面)
      "read_at": "2026-12-02T02:00:00.000Z",
      "condition": {
        "engine": { "kind": "wasm" | "native" | "external", "name": "<名前>", "version": "<版>", "sha256": "<64 桁 hex>" },
        "eval_sha256": "<64 桁 hex>" | null,          // 評価関数のファイルの SHA-256 (簡易 AI 等で無ければ null)
        "usi_options": { "<name>": "<value>" },        // アプリが送った USI option (Threads・USI_Hash・MultiPV・DrawValue* を含む、値は文字列)
        "stop": "nodes" | "time",                     // ノード数で止めたか、時間 (上限つき、または人が止めた・局面を移った) で止めたか
        "nodes_limit": 100000000 | null,              // stop = nodes のときだけ
        "time_limit_ms": 30000 | null,                // stop = time で上限があったとき。人が止めるまで読んだときは null
        "multipv": 3,
        "threads": 8,
        "hash_mb": 256,
        "draw_value_black": -70,                      // その読みに効いていた DrawValueBlack / DrawValueWhite (エンジンの既定値も含めて実際の値)
        "draw_value_white": 70
      },
      "result": {
        "completion": "completed" | "aborted",
        "nodes": 123456789,                           // 実測の合計ノード数 (最後の info の nodes)
        "time_ms": 30012,                             // 実測の時間
        "depth": 27, "seldepth": 40,
        "bestmove": "7g7f" | "resign" | "win" | null,
        "multipv": [                                  // MultiPV の順位順 (1 位が先頭)。切り詰めない
          { "move": "7g7f", "score": { "cp": 81 } | { "mate": -5 }, "depth": 27, "pv": ["7g7f", "8c8d", "..."] }
        ]
      }
    }
  ],
  "human_ok": ["<node id>", "..."],                   // 「人の判断で通す」の印を付けた局面 (その手を指した後の局面)
  "tree_requests": ["<node id>", "..."]               // 「この先を木で読む」の印を付けた局面
}
```

次の規則で書き出します。

- `score.mate` は正なら先手が勝つ詰みまでの手数 (plies)、負なら後手が勝ちます。勝ち側を表せないため mate 0 は書きません。`cp` も評価値です。
- `exclude_pass_lines = true` のときは、パスの手とその子孫の node、それらの局面の readings・human_ok・tree_requests を書き出しません。false のときはパスの手もそのまま書きます (`master app-import` が一覧にして止める)。
- 研究ノートで手番が同じ局面に別の手順で着くこと (合流) はあります。合流の判定は rshogi の側で局面の key (手数を除く SFEN) で行います。
- 各 node の `imported`、`imported_score`、`comment` は必須です。値が無い欄には明示的に `null` を書きます。
- 同じ局面の読みが複数あれば全部書きます (アプリはまとめない)。
- 未知の欄は読む側が拒否します (`deny_unknown_fields`)。版を変えるときは `version` を上げます。

### 取り込みから版の作成まで

```sh
book_mine master app-import --export study.json --master master/moves.tsv \
  --schema master/schema --slice slice.json --app-journal app-reads/app.jsonl \
  --out import-result --tree-own bw
```

1. `report.md` または `report.json` で、コメント、値の無い辺、短い読み、版のずれを確認します。手順・読み筋の合法性、親の参照、探索条件との整合を検査します。`imported_score` は報告に残します。局面の値には新たな読みを使います。
2. 未登録の条件があれば `conditions_add.tsv` の見出しを除いた行を `master/schema/conditions.tsv` に追加し、同じコマンドに `--force` を付けて再実行します。登録に使う schema の `sources.tsv` に出所 `app`、人の承認を使う場合は `lineage_kinds.tsv` に `app` を用意します。
3. 成功時に表示する `book_mine tree register --master master/moves.tsv --schema master/schema --journal app-reads/app.jsonl --since 研究ノート --conflicts conflicts.tsv --switch-rule propagated import-result/tree` で確認し、登録時は `--apply` を付けます。登録した元データから `master export` で版を作ります。
4. `tree_requests.jsonl` は計画に回し、積む対象と優先度を決めてから `tree enqueue --from` に渡します。書き出し内に受付がある場合は `--tree-own b|w|bw` が必要です。受付行の根は印の局面の手数付き SFEN です。depth の既定は 0（印の局面を読みます）です。その先を何手展開するかは計画で決める値なので、enqueue 前に depth を設定します。

エンジンは反復・スレッドごとの区切りで停止を判定するため、「上限の 10%（切り捨て）+ 1024 × threads」までのノード超過を許します。この幅は経験的な余裕で、厳密な根拠はありません。
時間条件にはこの検査を適用しません。中断したノード条件の読みは上限までの探索を保証できないため取り込まず、件数を報告します。bestmove が null のときは MultiPV の 1 位を使います。候補手も無い探索は台帳と木から除き、件数を報告します。

ノード数の下限は既定で 1 億です。同じ局面で値のある最も大きい読みが下限未満なら、その局面を報告し停止します。`human_ok` の局面は採用し、その短い読みで値が決まった手に `app:human-ok` を付けます。`--exclude-short` は承認のない下限未満の局面の読みを除きます。辺の値は子の読みから木と同じ規則で伝播し、子に読みがなければ親の MultiPV を使います。

木に載せる読みは追記後の app 台帳から選びます。同じ局面・同じノード条件の再読は、候補手の多い読みを優先し、同数なら実測ノード数、さらに同数なら読みのタグの辞書順で大きいものを選びます。`master export --journal` の深さにもこの順序を使います。同じ指紋・局面に標準台帳のノード読みがあれば、その深さを優先します。`tree/STATUS` が `DONE` になるのは app 台帳の追記が確定した後で、そこから登録できます。

`--slice` の content_sha256 が書き出しと違えば停止します。触った局面の rows_sha256 が変わった場合と、基の切り出しを渡さず比較できない場合は `--accept-drift` で承認できます。当時から元データに行が無かった局面、切り出しに入っていない局面は報告します。検査に失敗した取込は非ゼロ終了し、元データと台帳を保ちます。

`--app-journal` はアプリ専用の JSON Lines です。ファイル内容の SHA-256 を出所として記録し、同じ条件でも値や実測ノード数が異なる読みを個別に残します。条件と読み全体が一致する再取込は重複として数えます。時間条件に未対応のバイナリは時間の読みの行を読めません。時間の読みを含む台帳を import-journal する前に、その台帳を読む全マシンの binary を更新します。`--out` は出力一式のディレクトリで、既存のものを置き換えるには `--force` が必要です。`tree/` に登録用の手、選択した読み、手ごとの来歴、完了状態を置きます。

### 複数の serve の探索予約

同じ台帳を継続的に交換する環境で、任意の予約サーバーを使えます。
`BOOK_TREE_RESERVATIONS=127.0.0.1:7193` を設定すると、serve は探索開始前に TCP で
1 接続につき JSON 1 行を送り、応答 1 行 (256 バイト以内) を待ちます。認証や暗号化は
ありません。手元の信頼できるサービスか SSH 転送先だけに接続してください。

- 要求例 `{"key":"盤 手番 持駒","nodes":100000000,"multipv":3,"exact":null}`。
  短い読み、時間指定、条件固定の読みは exact に条件の指紋を入れます。
- `{"lease":"一意の文字列"}` で開始し、`{"busy":true}` なら約 5 秒後に再確認します。
- `{"renew":["継続中の予約"],"finish":[["終了した予約",true]]}` に `{"ok":true}` を返します。
  継続は約 30 秒ごと、終了は成功時 true、中断時 false です。返却の届かない予約はサーバーで
  期限切れにし、成功後は台帳の転送時間だけ他の探索を待たせます。
- 未設定なら従来通りです。通信エラーでは単独探索を続け、10 秒後から接続を再試行します。
  切断や失効、取り込み遅れによる重複はあり得ます。予約だけでは木に読みを追加しません。
