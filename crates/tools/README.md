**日本語** | [English](README.en.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi tools

将棋エンジンの対局評価、教師データの生成・加工、性能計測、定跡整備のツール群です。

| やりたいこと | 入口 |
|---|---|
| 研究ノートの記録つき書き出しを台帳と登録用の木へ取り込む | [book_mine master app-import](docs/book_mine.md#master-app-import-で研究ノートの読みを取り込む) |
| 台帳の上位二手の差から片側の一本道の区間を探す（走査上限あり） | [book_mine master one-way](docs/book_mine.md#master-one-way-台帳から一本道の区間を探す) |
| 木の main に値が近い候補手を到達重み順に一覧化し、両手番の候補を指定した再探索用のキューを出す。相手の応手を一部だけ辿った局面では、辿らなかった子に残りの重みを継承する | [book_mine master close-alternatives](docs/book_mine.md#master-close-alternatives-木の-main-に値が近い候補手を探す) |
| 内蔵 NNUE の `--fv-scale` と振り分けを指定して教師を再評価・前処理する | [rescore_psv](docs/rescore_psv.md) / [preprocess_psv](docs/preprocess_psv.md) |
| qsearch で局面が変わった教師行の mask と末端局面を出す | [preprocess_psv](docs/preprocess_psv.md) |
| 教師データを作る・加工する | [gensfen](docs/gensfen.md) / [データ処理の選び方](docs/pack_tools.md) |
| 棋譜を引き継いで1局指す | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| エンジンを対局で比較する | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| GUI やスクリプトからツールを呼ぶ（引数定義・引数だけの検証・進み・停止を JSON とファイルで扱う） | [ほかのプログラムからツールを呼ぶ](docs/job-interface.md) |
| 探索結果の一致を検証する（`--strict` で nodes・score・PV・bestmove、未完了・欠損を判定） | [compare_nodes](docs/compare_nodes.md) |
| 探索速度・DL の推論行数を測る | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| DL の方策・価値の一致率を測る、学習 PSV との重複を調べる | [dl_accuracy（ONNX Runtime の指定と実行例）](docs/dl_accuracy.md) |
| 探索定数を SPSA で調整する (複数の機械の worker に対局を任せる `--remote-worker`、run-dir の写しの照合 `--verify-resume` も) | [spsa](docs/spsa.md) / [運用手順](docs/spsa_runbook.md) |
| 多数の有効/無効・係数の効果を摂動つきの対局でまとめて測る | [spsa の測定](docs/spsa.md#摂動だけを掛けて主効果を測る) / [spsa_main_effects](docs/spsa_main_effects.md) |
| 自己対局 (先後交換ペア、`--unpaired` で単局も可) の定跡出口と、勝たなかった側が途中で有利になった局面 (`--chance-cp`) を件数と少数の ID 見本で集計し、木のキューの行と既存の木への不足手順の更新行を作る | [book_mine tree seeds](docs/book_mine.md#tree-seeds-自己対局から次に読む根を作る) |
| 台帳を共有して木を並列に読む (`--skip-gap` で短い読みの差が明確な局面の本読みを省略可。台帳の短い読みの印が条件とタグで食い違う行は除外・worker の探索スレッド数は `--threads` で指定可・`opts.extend` で段の上限の先を1位から延長し、`opts.extend_rounds` の回数まで FORCE で伸ばし直し可・`opts.settle_rounds` で伝播後の線だけを追加読み可（settle 開始後は先読みを停止）・`opts.stop_run` で `stop` 以上の値が同じ符号で続いた局面数に届いてから線を止められる・すべての読み条件を元の設定のまま共有し、木ごとに `opts.multipv` / `opts.nodes` と `require_condition` を指定可・実行中の台帳の一括追記（検査のメモリ上限つき、不正行と後続の値の衝突を集計して除外し、既存の同値行にも先読みの印を引き継ぐ。`--imported-journal` で取り込んだ行をエンジンが読んだ行と別のファイルに書ける）・読みがまだ無い要求局面の書き出し (`--pending-secs`)・計算量に上限のある任意の先読み・読みかけの局面の途中の上位の手で子を先に読む `--speculate-at`・その先読みを優先度の高い木で先に配る `--speculate-priority`・停止統計つき) | [book_mine tree serve](docs/book_mine.md#常駐) |
| 別の台帳の読みを取り込む (複数の台帳を 1 回で、`--offsets` で前回の続きから、`--exclude-readings` で指定した読みを除いて) | [book_mine tree import-journal](docs/book_mine.md#別の台帳の読みの取り込み) |
| 台帳の範囲と除外行を指定して木の写しと登録可否を出す | [book_mine tree estimate](docs/book_mine.md#写しの登録可否と台帳の範囲) |
| キューに積む前の木を台帳だけで組み、台帳から組める局面と次に読む局面を数える (`--fingerprint` で読む台の条件ごと、`--snapshot-root` で組めた所までの木と根ごとの main を書き出し、読み中の木の途中を見られる) | [book_mine tree estimate](docs/book_mine.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) |
| 複数台の残り・締めまでの読める量と未着手の木の価値・重複を点検し、未完了の木の再採点 (`--rerank-table` / `--rerank-out`、受付行の `group` の木を最小の priority にそろえる、`--add` の新しい木も同じ物差しで採点して `<prefix>_rerank-add.jsonl` に出す、対象の own ごとの walk 表が必須、元データは段ごとに最大 16 回逐次読み、更新行は hold・計画の出力と併用不可、`--rerank-tiers` で id・区分・今の priority の段の表を当てて priority と group を決める、名前を変えて移した写し (同じ根・同じ own) のある木の hold は外さない)・NOT_READY の続きの候補 (`--not-ready-out` / `--not-ready-table`、直前に送った id は `--not-ready-sent` で除外、計画と続きに同じ id が出る併用は出力前にエラー)・受付を送る行で置き換えた (NOT_READY の続きも含む) 木ごとの累積の帯 (`--band-per-tree`)・group ごとに締めまでに読み切る見込みの表 (`--group-table`)・hold 候補と移動・新規追加・手順足し込みの計画 (`<prefix>_plan.tsv` と台別 JSONL、台に入るかは priority の帯の量で判定、移し先は台全体の比 `--move-max-ratio` と帯の読み終わり時間 `--move-band-factor` (既定で有効) で上限を付け、進みの記録の無い台は受付の木を未着手として数える、帯ごとの読み終わり時間 `<prefix>_bands.tsv`、急ぎの帯の偏りを均す `--balance-priority`/`--balance-hours`) を出す (移動元の台へ送った足し込みを木と一緒に移す。重みが確定する own の止まりだけを reach-low にする) | [book_mine tree queue-review](docs/book_mine.md#tree-queue-review-台ごとの残りと未着手の木を点検する) |
| 外部の定跡の木を借りて自分の読みで値を付ける (唯一手の出口・確認点は子へ接続して読む。main は元データ全体で伝播し直した値で選び、nodes も合流後の最善手に揃える。未完了局面へ戻る出口の読みも登録を保留。`borrow cut --keep-exits` は指定した出口へ至る手順だけを残す) | [book_mine borrow](docs/book_mine.md#borrow-大きい定跡の木を借りる) |
| 木の読みを台帳と照合し、合流を含む値の由来を付けて元データに登録する (serve の稼働中も可、読みの条件が混ざる木は `cond` を手ごとに書く、局面を除外する `--skip-keys <FILE>`、反転キーの合流で止まる木ごとに独立に除く局面を探し (`--auto-skip-flip-jobs <N>`、既定 4)、残った問題 (木の組み合わせで止まる分) は全部の木の局面から並列に絞り (通らないときだけ木の組と局面の ddmin)、足す `--auto-skip-flip <OUT>`、curated の局面の main も替える `--replace-curated`、木の中で先を読んだ手 (`--bench-expanded`)、直接の読みの手と先を確かめられない手 (`--bench-single`) を差が `--alt-gap` 以上でも bench で残す指定、成れる角・飛・歩の不成は main・alt から record にし木の手からも外す、`--single-enqueue-out` の行に `--walk-table` の辿りの重み・下限 `--single-min-weight`・重みの帯ごとの priority `--single-priority-band`) | [book_mine tree register](docs/book_mine.md#定跡の元データへの登録) |
| 読み終わった木の出力先を根の下から集め、登録済み・未完了・id の接頭辞・段 0 だけ・外した読みそのもの (key・nodes・sec が全部一致) を含む木・登録済みの木や先の候補と内容が同じ写しを判定つきの表に出し、残りを `tree register` に渡す一覧にする | [book_mine tree inventory](docs/book_mine.md#tree-inventory-登録していない読み終わった木の一覧) |
| 完了した木の延長線と伝播後の最善手の違い、実戦手からの最善手順を調べる | [book_mine tree lines](docs/book_mine.md#tree-lines-延長線と実戦手の打ち切り理由) |
| 配る前の機械で book_mine の指し手生成と局面の更新が動くかを短く確かめる (その CPU に無い命令で build したものを見分ける) | [book_mine self-check](docs/book_mine.md#self-check) |
| 複数のserveの進み・1 engine と全 worker の NPS・NOT_READYの終了件数・世代別の深さ・先後別に重複を除いたDONE実績による残り・idleまでの時間を表示する | [book_mine tree status](docs/book_mine.md#tree-status-複数の台の進みと-idle-までの時間) |
| 対局の定跡オプションで定跡が発動しない局面・過去の局面へ戻っても定跡が選びうる手を配備の前に数える | [book_option_check](docs/book_option_check.md) |
| 定跡の 13 列の元データ・読み条件・値の由来・schema の語彙・合法手と、main・alt に成れる角・飛・歩の不成が無いことを検査する | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| 元データに行を追加・置換する（curated の全列置換と、手順から固定の main を作る `--line` に対応） | [book_mine master add](docs/book_mine.md#master-add-元データへの行の追加と置換) |
| 序盤の main の替わりを継続手数で hold / replace に分け、指定キーを優先して保留する (`--continuation`・`--hold-keys`・`--deep-opp-freq`・`--deep-min-games`)。hold の継続が足りない枝の途切れた局面の一覧 (`--cuts-out`) と、そこを根にした木のキューの行 (`--cuts-enqueue-out`、既存キューによる除外 `--cuts-exclude-queue`) | [book_mine master hold-early](docs/book_mine.md#master-hold-early-序盤の-main-の替わりを保留に戻す) |
| 読みのログから先頭値との平均差で追加・更新候補と報告を作る（`--alt-gap` で代替手の点差を指定。変更がある既存行の注記に追記） | [book_mine master add-reads](docs/book_mine.md#master-add-reads-読みから追加候補を作る) |
| 元データから定跡・プリセット・条件と探索深さの注釈を書き出す（元データと到達局面の検査、tree 台帳の解析・検証を並列に行い、失敗時は既存出力を復元） | [book_mine master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) |
| 定跡の元データを検査する（局面検査のスレッド数は `RAYON_NUM_THREADS` で指定可） | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| 注目の線から元データと DONE の木を合わせ、伝播値つきの定跡をビュアー用に作る | [book_mine master line-db](docs/book_mine.md#master-line-db-注目の線を辿る定跡) |
| 手数を除いた SFEN 順の定跡から自分の最善手と行き先に定跡手がある相手の応手を辿り、指定した値以上の出口に着く線を変化つき UTF-8 KIF にする。相手の未展開の応手も含めるには `--include-unexpanded-replies` を指定 | [book_mine master kif-tree](docs/book_mine.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す) |
| 研究ノートに取り込む定跡の木を、合流と循環を除き、候補手・評価値・条件・出所つきの JSON に切り出す | [book_mine master slice](docs/book_mine.md#master-slice-で注目の線を-json-に書き出す) |
| 2 つの定跡の局面と手の差分を表示する | [book_mine master diff](docs/book_mine.md#master-diff-2-つの定跡の差分) |
| 書き出した定跡とプリセットを検査する | [book_mine master check](docs/book_mine.md#master-check-書き出した定跡とプリセットの検査) |
| 伝播の切れ目の局面を重み順に並べ、既存の木との重複を除いたキューにする `--bridge-enqueue-out` と、main の置換と、curated を保護し main の置換・選び直しの後に判定する悪い alt の bench（控え）への降格・値が `--bad-eval` より大きく基準との差が `--demote-line` (既定 100) 未満の控えの復帰と、main・alt の無い局面の控えの main・alt への復帰（値のある控えの 1 位を値によらず main に、残りを alt にしてから伝播する。`--out-db` の depth の列は値の出所 (1 は読みの値、2 は伝播)、`--out-db` には読みの値の無い bench の手 (合流手の行など) も伝播のグラフに入って値が付けば載せる。`--apply`・`--replace-curated`・`--demote-alts`・`--revive-bench`。降格・復帰は `--demote-line 100`、点検・main 置換は `--line 40`。`--opp-records` で相手の record も、`--opp-bench` で相手の bench も伝播に使い、反転した局面へは辺を張らない。成れる角・飛・歩の不成は main・alt から record にし、控えからも戻さない。`--single-enqueue-out` の行に `--walk-table` の辿りの重み・下限 `--single-min-weight`・重みの帯ごとの priority `--single-priority-band`） | [book_mine master audit](docs/book_mine.md#master-audit-定跡の元データの点検) |
| 自分は main (`--own-alts` で alt も)、相手は強い対局の頻度か大きい定跡の手で指すとして辿り、自分が読み始める局面と重みを出す (`--opp-records` で代表手順の停止局面と 10・20 手前に着いた対局の局数・得点・勝敗を集計) | [book_mine master walk](docs/book_mine.md#master-walk-自分が読み始める局面と重み) |
| 自前の main と外部定跡の最善・指定点差以内の手をぶつけ、定跡切れ・値の出所・外部定跡の続き・強い対局の局数と得点を一覧にする | [book_mine master compare](docs/book_mine.md#master-compare-自前の定跡と外部定跡の突き合わせ) |
| 対局の抜け・受付の被覆を調べ、抜けをつなぐ木や実戦の線を両側で舗装する木を局ごとの優先度つきで出す | [book_mine master game-gaps](docs/book_mine.md#master-game-gaps-対局の手順と元データの抜け) |
| 負けた局の崩れと伝播後の実戦手の値を照合し、崩れまでの抜けをつなぐ木を出す | [book_mine master game-pave](docs/book_mine.md#master-game-pave-負けた局の崩れまでを定跡につなぐ) |
| 対局で定跡を出たときの定跡の値と値の出所、出口から N 手後の評価値・勝敗を局ごとに並べ、版ごとに食い違いの件数を要約する | [book_mine master exit-drift](docs/book_mine.md#master-exit-drift-定跡を出たときの値とその後の評価値勝敗) |
| csa_client の対局で長く読んだ手を、時間で止めた読みの条件つきで `tree import-journal` が読む台帳の行に変換し、`conditions.tsv` に足す行の候補を出す | [book_mine master game-reads](docs/book_mine.md#master-game-reads-対局で長く読んだ手を条件つきの読みに変換する) |
| 定跡の局面を別のエンジンで読み、元データの main の値と大きく割れる局面を、木の根の候補の表と木の行の案として出す (元データには書かない) | [book_mine master cross-read](docs/book_mine.md#master-cross-read-別のエンジンで読んで-main-の値と割れる局面を出す) |
| 初期局面または指定手順の後から先手と後手の main を交互に辿り、切れた局面と理由、own=bw の木の行、伝播値つきの KIF を書き出す。循環判定には指定手順中の局面も含める | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| walk の止まりと伝播の切れ目・定跡に戻る手の表を合わせ、出口を有望・塞ぎたい・浅い・値の出所が弱いに分けた表と Markdown の報告を出し、good 以外の出口を木の計画にする (元データの行が無い未決着の末端まで続く場合はそこを根にする。根の移動時は出口と続きの先の受付を照合。局面の番号は全部の節で「何手目」= その局面で次に指す手の番号、先手番は奇数・後手番は偶数。表は局面の手番 `turn` と `move_number` の列を持ち、偶奇が合わなければエラー。手順照合と各出口の処置は `path`・`enqueue` 列に表示。`--exclude-through` で指定局面を通る出口を積み荷から除外) | [book_mine master exit-report](docs/book_mine.md#master-exit-report-版ごとの出口の報告) |
| 戦型の候補ごとに、RAMU の手番の決めた局面で main の代わりに決めた手を指して辿り、出口の値・確度・強い対局の実績・危ない局面を通る重み・分岐の後の相手の手を比べる表と Markdown の報告を出す (報告の局面の番号は「何手目」= その局面で次に指す手の番号) | [book_mine master opening-report](docs/book_mine.md#master-opening-report-戦型の候補を比べる表) |
| walk と同じ辿りで RAMU の手番の局面の main の伝播の値と外部定跡の値を比べ、食い違う局面の表と Markdown の報告、定跡が切れた所を根にした木のキューの行を出す (受付の木の照合つき) | [book_mine master opp-book-diff](docs/book_mine.md#master-opp-book-diff-外部定跡と食い違う局面) |
| 自分は main、相手は main・alt を指して辿れる出口を層ごとの外部ソート・到達済みキーのマージで分類し、既存の木との重複を除いてキューにする | [book_mine master exits](docs/book_mine.md#master-exits-元データを辿って出口を列挙する) |
| Threat の幅を縮め、速度試験用 net を作る | [resize_nnue_threat](docs/resize_nnue_threat.md) |
| LayerStacks の FT と L1 の列を並べ替える | [permute_nnue_ft](docs/permute_nnue_ft.md) |
| その他のツールを探す | [目的別の全ツール一覧](docs/tools-reference.md) |

`tree serve` の起動時の並列処理のスレッド上限と計測ログは [常駐](docs/book_mine.md#常駐) を参照してください。

`master audit --opp-joins` は、元データの局面へ直接着く相手の合法手のうち、行き先の値が分かる手を伝播に加えます。詳細は [audit の相手の合流手](docs/book_mine.md#相手の合流手) を参照してください。`--with-bench`・`--with-joins` は bench と合流手を両方の手番で使い、1 つのグラフで解きます ([両方の手番を 1 つのグラフで解く](docs/book_mine.md#両方の手番を-1-つのグラフで解く))。

`master audit --deep-plies N`（N は 1 以上）は、両方の手の先で元データの main が N 手以上続けば線未満も対象にします。直接のキーが無いときは反転キーでも続きを辿ります。
`master audit` と `tree register` の `--switch-rule propagated` は線を使わず、1 位の値が手の先の局面から来ていれば main の値の出所によらず差が 1 でも main を替え、1 位が 直接の読みなら替えずに、その手を伸ばす木の行を `--single-enqueue-out` に出します (`--exclude-queue` で既に積んだ木を除く)。
`master cycles` と `master rejoin` は `--direct-lookup` で、対局で定跡を直接のキーだけで引く (先後反転した局面の項目を引かない) 前提で値を伝播し、反転キーで合流した局面では止まりません。確かめなかった局面の数を標準エラーに、一覧を `--direct-lookup-table <PATH>` に出します。

`master audit` と `master rejoin` の重み (`--opp-freq`) は `--opp-book <PATH>` で、局数が足りない局面と局数の少ない手に行く分を大きい定跡の手で辿ります (`master walk --opp-book` と同じ割り振り)。
`master audit` と `master hold-early` は `--deep-opp-freq <PATH>` で頻度定跡を渡すと、相手の main に加えて `--deep-min-games <N>` (既定 3) 局以上の応手をすべて辿り、最短の継続手数で判定します。頻度定跡は読み込み時に下限未満の手を除外します。audit では `--deep-plies` が必要で、`--deep-min-games` の明示指定には頻度定跡が必要です。

控え（bench）の復帰は `tree register`（控え自身の source 保護を適用）と `master audit --revive-bench` で行い、`borrow value` では復帰させません。書き出しでは record と同じく DB に -30000 で残し、プリセットから除きます。

特徴量・手ラベルと共有 ONNX 推論 API は [rshogi-dl](../rshogi-dl/README.md) を利用します。既存のツールの cp 出力は変更しません。MCTS の外部エンジン接続は [rshogi-dl-usi](../rshogi-dl-usi/README.md) を参照してください。

## ビルドと実行

リポジトリのルートで実行します。必要な Rust 環境は [ビルド手順](../../docs/build.md) を参照してください。
以下は Bash / Git Bash で実行する例です。Windows native のエンジンの実行ファイルには `.exe` を付けます。

```bash
cargo build --release -p tools --bin shuffle_psv
cargo run --release -p tools --bin shuffle_psv -- --help
```

通常は必要なバイナリだけを `--bin` で選びます。`kifu_player` と `dlshogi-onnx` は
既定で有効です。基本 plane / token モデルを使う4ツールは
[ONNX モデルの入力](docs/onnx-models.md) を参照してください。TUI・ONNX 依存を外す場合は
`--no-default-features --features nnue-arch` をビルド引数に追加します。
`prepack_nnue` は追加の `--features prepacked-nnue` が必要です。
既定の `nnue-arch` は汎用実装と 1536x15x32・1536x15x64・2304x15x64、5 種の FT の静的実装を含み、
対応する拡張なしの LayerStacks を静的に読みます。PSQT・Threat・effect bucket・
`ls_bucket=` 指定、別の寸法、prepacked、architecture override は汎用実装を使います。
別の寸法は `--features layerstacks-<サイズ>` の追加でも静的に読めます。`<サイズ>` の中央の数は
shortcut を除いた数です。実寸法との対応は [NNUE 対応表](../../docs/nnue-supported-architectures.md#layerstacks) を参照してください。
gensfen と rescore_psv の NativeBackend は読み込みログに
`NNUE LayerStack implementation=static|dynamic` を出力します。
1 つの NNUE 構成だけを入れた速い build (`rescore_psv`・`gensfen` など、rshogi-core の NNUE の評価・探索を直接呼ぶツール) は
[rescore_psv の単一構成の build](docs/rescore_psv.md#単一構成の-build) を参照してください。
`rescore_psv` の `--dlshogi-onnx-model` は基本 plane 形式と `stm-tokens-v1` のモデルを受け付けます。
対応する EP と入出力契約は [rescore_psv](docs/rescore_psv.md#stm-tokens-v1-モデル) を参照してください。
外部 USI の `info string Error:` では処理を停止し、不正な評価値を保存しません。
`expand_psv_from_policy` は基本 plane 形式、`stm-tokens-v1`、拡張 plane 形式（AobaZero）の方策入力に対応します。
対応する EP と入出力契約は [expand_psv_from_policy](docs/expand_psv_from_policy.md) を参照してください。
静的 LayerStacks を直接読む診断ツール (`bench_nnue_eval` / `eval_sfens` / `nnue_saturation` /
`verify_nnue_accumulator`) には、tools の `layerstack-arch` feature (`nnue-arch` に含まれる) が必要です。
診断するモデルに合わせてサイズを指定します。feature 名の中央の数は shortcut を除くため、
実寸法が 1024×16×64 のモデルには `layerstacks-1024x15x64` を使います。
サイズの対応は [NNUE 対応表](../../docs/nnue-supported-architectures.md#layerstacks)を参照してください。

[`eval_sfens`](docs/eval_sfens.md)、[`nnue_saturation`](docs/nnue_saturation.md)、
[`bench_nnue_eval`](docs/bench_nnue_eval.md) は、ネットに `ls_bucket=` がある場合に
その routing を自動選択します。LayerStacks は最大 64 bucket（PSQT 付きは最大 32）、`ls_bucket=` は最大 3 軸です。
[`nnue_saturation`](docs/nnue_saturation.md) は net の QA（127 または 255）を FT 因子の飽和判定に使います。
`eval_sfens` の L1 診断と `bench_nnue_eval` の dense 部の計測では、ネットの QA と Threat 設定で L1 入力を生成します。
`gensfen` などの native ツールもヘッダの spec を自動選択します。
各ツールのオプション指定は [LayerStacks routing 対応表](docs/nnue-routing.md) を参照してください。
LayerStacks-DenseConcat の照合では、FT 幅と Threat 幅に合う
[`eval_sfens` の専用 edition](docs/eval_sfens.md#layerstacks-denseconcat) を使います。

## クイックスタート

教師データ・NNUE モデル・進行度係数は repo 外の共有 root に置き、
環境変数 `SHOGI_DATA` に設定してください。以下の入力ファイルはあらかじめ用意します。
出力は実行ごとに別名にすると前回の結果を保持できます。

### 教師データの生成とシャッフル

[nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) で、NNUE または ONNX モデルを使った MCTS 自己対局から HCPE3 教師を生成できます。合法手の事前確率は一様のほか、子局面の NNUE 評価や静止探索の値からも作れます (`--prior`)。根の候補の統計は JSON Lines に出力でき、強制探索と事前確率の持ち上げに応じて方策教師の訪問数を調整できます。根の事前確率には Dirichlet 雑音も指定できます。葉と根の df-pn には個別にノード上限を指定でき、どちらも受け方に分岐のある詰みを採用します。 LayerStacks の NNUE はヘッダの `ls_bucket` 設定を利用できます。
`--onnx` を指定すると、1 対局ずつ DL モデルの方策と価値で生成できます。
[select_disagreement_starts](docs/select_disagreement_starts.md) で詰みラベルを除き、DL の評価範囲内で差の大きい開始局面を選び、`--startpos-file` で指定できます (`--output-format position` で gensfen の `--startpos-file` にも渡せます)。生成時には投了閾値と監査用の続行対局も指定できます。
[hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) で、HCPE3 から訪問数付きの DL 学習行を作れます。`--skip-invalid-games` で非合法手などを含む対局を除外できます。`--value-eval-weight` で勝敗と局面評価を混合できます。反復・詰み評価の末尾・最大手数終局も指定して除外できます。`--auxiliary-targets` で、相手の次の手・終局までの手数・終局理由を学習の補助の教師として足せます。

[psv_to_dl_rows](docs/psv_to_dl_rows.md) で、シャッフル済みの PSV を DL 学習行として直接読めます。ONNX の方策付けと HCPE3 保存も選択でき、GPU メモリ上限は必要に応じて指定します。単一ラベルと dual-label を指定でき、再開時は指定した行へ seek します。
[psv_to_hcpe3_policy](docs/psv_to_hcpe3_policy.md) で、PSV に ONNX モデルの合法手方策を付けて DL 学習用 HCPE3 を作れます。PSV の padding や入玉区分でモデルを切り替えられます。
[hcpe3_fit_eval_scale](docs/hcpe3_fit_eval_scale.md) は原本ごとの評価値の尺度を推定します。出力の `inverse_a` を行変換の `--value-eval-scale` や再ラベルの `--eval-scale` に使えます。
[relabel_hcpe3](docs/relabel_hcpe3.md) は HCPE3 の訪問分布と手別評価値に ONNX モデルの方策と勝率を混ぜます。
[hcpe3_duplicate_stats](docs/hcpe3_duplicate_stats.md) の `--conflict-rates` で系列内・手数帯内の衝突率を出せます。既定では、HCPE3 の学習行にある同一局面の重複率と教師ラベルの食い違いを集計できます。

```bash
# model.bin は使用する評価関数に置き換える。
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"
cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

`gensfen` は終了時に局面数を表示し、指定先へ PSV と結果 JSONL を保存します。
`search-tree-sample` feature では、探索木内の局面を別の PSV に採取することもできます。
採取した局面はマーカーを保持したまま再評価・展開できます。
[rescore_psv](docs/rescore_psv.md) は ONNX の全 PSV への追記再開時に既存出力を照合します。基本 plane 形式では value だけの ONNX（`output_policy` なし）も読みます。
[psv_entered](docs/psv_entered.md) は入玉の行の抜き出し、dual-label PSV の作成、入玉の base score の差し替え、`merge-score` による単一ラベルの score 差し替えに使います。
[expand_psv_from_policy](docs/expand_psv_from_policy.md) は展開先の局面にも親のマーカーを引き継ぎます。
LayerStacks の routing・進行度係数が必要なモデルは
[起動時の設定条件](docs/nnue-routing.md#起動時の設定条件)に従って指定してください。
`shuffle_psv` のチャンク指定は全件のメモリ保持を避けるためです。メモリ・一時ディスク容量と
中断時の扱いは [shuffle_psv](docs/shuffle_psv.md)、生成の drain・再開は
[gensfen](docs/gensfen.md) を参照してください。学習自体は外部トレーナーで行います。
[bullet-shogi](https://github.com/SH11235/bullet-shogi/tree/shogi-support) を使う場合の学習手順は、そちらの文書を参照してください。

### 2 エンジンの対局と集計

評価関数などの初期設定が済んだ USI エンジンを用意します。
同じバイナリでモデルを比較する例は [tournament](docs/tournament.md) を参照してください。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"
cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

`--games 10` は各方向 10 局なので、この例は先後を交換して計 20 局です。
開始局面集を使う比較では `--startpos-file` を追加します。
Fischer 時計の NPS による補正（`--nps-scaling`）と Linux の NUMA 固定（`--cpu-affinity numa`）は
[tournament の時計補正と CPU 割り当て](docs/tournament.md#機械の速さによる時計の補正---nps-scaling)を参照してください。
engine ごとの相手手番思考は `--ponder 0:true 1:false` で指定できます。
的中時は PV の先頭と bestmove の一致を確認して評価値を採用し、厳密な主 PV は個別に検査します。
詳しくは [ponder の設定と CPU 割り当て](docs/tournament.md#相手手番の思考ponder)を参照してください。
3 本以上で対局する場合、各 worker のエンジン常駐数は既定で最大 2 本です。
変更するには [`--max-live-engines-per-worker`](docs/tournament.md#エンジンの常駐数とメモリ)を使います。
中断・動的な局数変更・SPRT は [tournament](docs/tournament.md)、
起動時のページ種別や不完全な対局入力の扱いは [analyze_selfplay](docs/analyze_selfplay.md) を参照してください。
`engine_init.jsonl` には起動・初期化の失敗も記録し、プロセスを生成できなかった場合の PID は `null` です。
`tournament` は対局中や `new_game` での `info string Error:` を対局エラーとして再試行します。
起動・初期化時にこの通知を受けると大会を停止します。
通常の対局 worker 終了時にエンジンの異常終了や終了待ち期限後の強制終了を検出した run は無効とします。
終局時に ponder を回収できず退役する際は、未回収のエンジンが強制終了処理より前に非ゼロまたはシグナルで終了したと確認できた場合、対局結果を残して run を無効とします。
利用者の中断時、または Windows で Ctrl-C 相当の終了コードだけを確認した場合は、この理由では無効にしません。
詳しくは [中断時の結果保存と終了状態](docs/tournament.md#中断時の結果保存と終了状態) を参照してください。

### 探索の動作確認

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

駒得評価で短く探索し、コンソールに NPS、`benchmark_results/` に JSON を保存します。
NNUE を使った性能比較では `--nnue-file` と必要な routing を明示し、
[benchmark](docs/benchmark.md) または [search_only_ab](docs/search_only_ab.md) の条件を揃えて計測します。

## 共通の注意と関連資料

- 各 CLI の全オプションは `cargo run --release -p tools --bin <名前> -- --help` で確認できます。
- 共通の入力ファイル収集は、読めないディレクトリを黙って除外せずエラーを返します。
- 入出力の保護・上書き・再開の契約はツールごとに異なります。各 doc の出力に関する説明を確認してください。
- [prep_hcpe](docs/prep_hcpe.md) はメモリ予算に応じて shuffle 方式を切り替え、開始時に使用量の見積もりを表示します。
- [HCPE の 38 byte 形式と padding](docs/hcpe-format.md)、[LayerStacks routing・進行度係数・bucket 数の警告](docs/nnue-routing.md)。
- CSA client のログは単局集計です。未決の対局は勝敗集計・教師抽出から除外し、SPRT の対象にしません。
  詳細は [解析](docs/analyze_selfplay.md) と [KIF 変換](docs/jsonl_to_kif.md) を参照してください。
- [jsonl_to_kif](docs/jsonl_to_kif.md) は meta の対局者ラベルを使い、先後交換を反映した KIF を出力します。
- Floodgate の HTTPS 取得は OS の証明書ストアを使います。最小 Linux コンテナには `ca-certificates` を用意してください。
  暗号 provider は `ring` で、ビルドには C コンパイラが必要です（CMake / NASM は不要）。
- [コマンド例集](examples/README.md)、[教師データの追加パイプライン](docs/training_data_pipeline.md)。
- CSA 接続クライアントは別 crate です。[csa_client の手順](../rshogi-csa-client/examples/README.md)を参照してください。

`master rejoin` は `--opp-records --opp-bench --bridge-replies` で点検と同じ相手の手と伝播を使えます。`master exit-report` の切れ目は、walk の RAMU の側が局面の手番と一致する組だけで重みと目標を判定します。目標に届く木の出口は、元データの一本道を辿って有望と未決着に分けます。`--settle-run` は一本道の末尾で同符号かつ絶対値が `--settle-cp` 以上となる連続局面数 (1〜10、既定 1)。`--stop-run` は積む木の打ち切りに必要な連続局面数 (1〜10、省略時は受付の既定)。`--own-alts` では walk の止まりの局面も含めて自分の代替手を報告し、着手直後に相手の合法手があり、除外されない経路に未決着の alt がある根を積みます。

元データ間の main の変更・到達手順・応手継続率は [book_mine master main-changes](docs/book_mine.md#master-main-changes-元データの-main-の変更)、台帳の範囲固定・検証結果の再利用は [master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) の `--journal-limit`・`--journal-cache` を参照してください。保存失敗は警告と件数を標準エラーに表示します。
`book_option_check` は `BookMoves=0` も定跡無効と判定します。`psv_dedup_partition` の処理中断後は再開記録があれば `--dedup-only --resume` が使えます。
