# rshogi tools リファレンス

[クイックスタート](../README.md)から始め、用途に合うツールの詳細を開いてください。
一覧は `src/bin/` の全バイナリを含みます。個別 doc がない補助ツールはソースへリンクしています。
全オプションは `cargo run --release -p tools --bin <名前> -- --help` で確認できます。
静的 value / policy 推論に使うモデルと対応ツールは [ONNX モデルの入力](onnx-models.md) を参照してください。

[木の写し](book_mine.md#写しの登録可否と台帳の範囲) は `tree estimate --partial-registration` で登録可否を記録できます。`tree inventory --validate-registration` で木ごとの読み込みを検査し、`tree register --node-sources` で採用した木を確認できます。

研究ノートの記録つき書き出しは [book_mine master app-import](book_mine.md#master-app-import-で研究ノートの読みを取り込む) で取り込めます。

`book_mine master rejoin` の応手集約とメモリの扱いは[詳細](book_mine.md#master-rejoin-相手の手で定跡に戻ると値が下がる局面)を参照してください。

[`book_mine master audit --opp-joins`](book_mine.md#相手の合流手) は、元データの局面へ直接着く相手の合法手のうち、行き先の値が分かる手を伝播に加えます。`--with-bench`・`--with-joins` は bench と合流手を両方の手番で使い、1 つのグラフで解きます ([両方の手番を 1 つのグラフで解く](book_mine.md#両方の手番を-1-つのグラフで解く))。

対局の手順にある元データの局面・手の抜けと受付の被覆は [`book_mine master game-gaps`](book_mine.md#master-game-gaps-対局の手順と元データの抜け) で一覧にできます。`--line` では抜けの有無によらず、勝った側の stop・負けた側の崩れまで実戦の線に両側の根を置きます。追加の根だけでは被覆にせず、CSA の同じ行の読み筋コメントも出口判定に使います。負けた局の崩れと伝播後の実戦手の値を照合し、そこまでの抜けをつなぐ木を出すには、pair JSON Lines 専用の [`book_mine master game-pave`](book_mine.md#master-game-pave-負けた局の崩れまでを定跡につなぐ) を使います。受付行の memo に局名と根の手数を残します。棋譜と audit DB の照合は外部ソートを使い、全局の ID・局面キー・audit の値をメモリに保持しません。対局で定跡を出たときの定跡の値・値の出所と、出口から 10・20・40 手後の評価値・勝敗を版ごとに並べるには [`book_mine master exit-drift`](book_mine.md#master-exit-drift-定跡を出たときの値とその後の評価値勝敗) を使います。対局で長く読んだ手を条件つきの読みとして台帳の形に変換するには [`book_mine master game-reads`](book_mine.md#master-game-reads-対局で長く読んだ手を条件つきの読みに変換する) を使います。定跡の局面を別のエンジンで読み、main の値と割れる局面を木の根の候補として出すには [`book_mine master cross-read`](book_mine.md#master-cross-read-別のエンジンで読んで-main-の値と割れる局面を出す) を使います。

自前の定跡と外部定跡の最善・指定点差以内の手の突き合わせは [`book_mine master compare`](book_mine.md#master-compare-自前の定跡と外部定跡の突き合わせ) を使います。

キューに積む前の木が台帳からどれだけ組めて、次に何局面を読むかは [`book_mine tree estimate`](book_mine.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) で数えられます。読み中の木を台帳から組み直し、組めた所までの木と根ごとの main を書き出すには、同じコマンドの [`--snapshot-root`](book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) を使います。

配る前の機械で book_mine が動くかは [`book_mine self-check`](book_mine.md#self-check) で確かめられます。

[`book_mine tree serve` の起動時](book_mine.md#常駐) は台帳の検査と木の初回展開を専用プールで並列に行います。全部の木を並列に展開し、結果を受付順に反映します。起動処理の所要時間を段ごとに標準エラーへ出します。

[`book_mine tree serve`](book_mine.md#常駐) の `--threads` で、worker ごとのエンジンの探索スレッド数を指定できます。唯一手の先に合法手がない場合はエンジンで読みます。この版以降の木の出力は、この版以降の `book_mine` で読んでください。木の合法手が唯一の局面は原則読まず、段数・STOP の上限を越えてその手を伸ばし、子の伝播値を使います。

`book_mine tree serve --skip-gap <cp>` は、短い MultiPV 2 の読みで差が明確な局面の本読みを省略します (`--skip-nodes`、既定 1000000)。省略した局面は子の値を伝播する `skipped` 構造行として記録します。短い読みは専用タグと条件の指紋で本読みと区別し、両方の印が一致する行だけを再利用します。伝播値が短い読みの 2 位を下回れば本読みを求めます。詳細は [tree の展開規則](book_mine.md#tree-台帳を共有する独立した木) を参照してください。

木の `opts.stop_run` (既定 1) を 2 以上にすると、1 位の値の絶対値が `stop` 以上の局面が同じ符号で `stop_run` 局面続いてから線を止めます。合流する局面は、入る親の全部が連続を満たすときだけ止めます。`tree serve`・`tree enqueue`・`tree estimate` の `--stop-run` が行で省いたときの既定です。この項目を持つ行は、対応した版の `book_mine` だけが受けます。詳細は [常駐](book_mine.md#常駐) の展開規則を参照してください。

定跡の書き出しは [`book_mine master export`](book_mine.md#master-export-定跡プリセット注釈の書き出し) の `--threads` で元データの局面検査、台帳の解析・検証、応手グラフ構築、到達局面の検査を並列化できます。すべての台帳の読み取り長を指定したときはキャッシュの照合も並列化し、台帳の採用順とエラー順を維持します。

[`book_mine master validate`](book_mine.md#master-validate-元データの全件検査) などの局面検査は `RAYON_NUM_THREADS` でスレッド数を指定でき、既定は利用可能な論理 CPU 数と 16 の小さい方です。

台帳から片側の一本道の区間や指定手順の上位二手を一覧にするには [`book_mine master one-way`](book_mine.md#master-one-way-台帳から一本道の区間を探す) を使います。追加のエンジン探索は行わず、区間の走査量は `--max-visits` で制限できます。

木の main に値が近い候補手を元データから探し、到達重み順の一覧と両手番の候補を指定した再探索用のキューを作るには [`book_mine master close-alternatives`](book_mine.md#master-close-alternatives-木の-main-に値が近い候補手を探す) を使います。
相手の応手を一部だけ辿った局面では、辿らなかった main と alt の子に walk の `rare` 行と同じ重みを継承します。

## 教師データの生成・変換・加工

| ツール | 用途 |
|---|---|
| [`gensfen`](gensfen.md) | エンジン対局から PSV / pack / hcpe3 教師を生成。任意で探索木標本 PSV も出力。評価値での打ち切り・探索ごとの nodes の揺らし・探索定数のファイル・ランダムムーブの SEE の下限と乱択後の足切りを指定できる |
| [`nnue_mcts_gensfen`](nnue_mcts_gensfen.md) | MCTS 自己対局から訪問数付き HCPE3 を生成。NNUE（LayerStacks のヘッダ設定を含む）または ONNX、HCP 開始局面、投了監査、根の診断出力、通常予算の手での強制探索・候補の持ち上げ・Dirichlet 雑音、既定で無効の葉と根の df-pn に対応 |
| [`select_disagreement_starts`](select_disagreement_starts.md) | 詰みラベルを除き、DL の評価範囲内で深い探索との評価差が大きい開始局面を HCP、または gensfen が読む 1 行 1 局面の `position sfen` 行に抽出 |
| [`nyugyoku_gensfen`](nyugyoku_gensfen.md) | CSA から入玉局面を抽出し gensfen 用開始局面を生成 |
| [`policy_rollout_psv`](policy_rollout_psv.md) | ONNX policy で局面を進め、value 評価付き PSV を生成 |
| [`shuffle_psv`](shuffle_psv.md) | seed とチャンクサイズを指定して PSV をシャッフル |
| [`split_psv`](split_psv.md) | PSV を件数・容量で分割し、入力を出力 alias から保護 |
| [`merge_psv`](merge_psv.md) | 複数 PSV を指定順にストリーミング結合 |
| [`prep_hcpe`](prep_hcpe.md) | hcpe の汚染・重複除去、予算内のメモリ内 shuffle / ディスク切替、メモリ見積もり、件数制限・分割 |
| [`preprocess_psv`](preprocess_psv.md) | 内蔵 NNUE の `--fv-scale` と進行度の振り分けを指定可能。qsearch の末端局面への置換、入力・出力行基準の変更 mask、変更行の末端 PSV と入力番号の出力 |
| [`filter_teacher_data`](filter_teacher_data.md) | 王手・評価値による抽出、クリップ、統計出力 |
| [`psv_profile`](psv_profile.md) | 手数・入玉・宣言・勝敗の分布と、棋譜順 PSV の対局ごとの終局を集計 |
| [`validate_psv`](validate_psv.md) | PSV の不正局面を検出・除去し、入力 alias を拒否 |
| [`validate_sfens`](../src/bin/validate_sfens.rs) | SFEN テキストの不正局面を検出・除去 |
| [`relabel_psv`](relabel_psv.md) | 勝敗による score 置換、宣言勝ち・diversion の検査 |
| [`rescore_psv`](rescore_psv.md) | 内蔵 NNUE の `--fv-scale` と進行度の振り分けを指定可能。NNUE / 探索 / 外部 USI / ONNX で再評価し、探索木標本マーカーを保持。ONNX の全 PSV への追記再開では既存出力を入力と照合。score sidecar に対応。探索はスレッド数によらず同じ出力。ONNX は基本 plane 形式・stm-tokens-v1（`--dlshogi-onnx-model`）と拡張 plane 形式（`--onnx-model`）に対応し、基本 plane 形式と stm-tokens-v1 は `--onnx-tensorrt` で TensorRT FP16 を使える。1 回の実行に渡した全ファイルでセッションを使い回し、`--onnx-gpu-id 0,1` で複数 GPU を使える。基本 plane 形式では value だけの ONNX（`output_policy` なし）も読む。外部 USI の明示エラーは失敗として停止 |
| [`rescore_hcpe`](rescore_hcpe.md) | hcpe の eval を固定 depth の NNUE 探索で再評価・再開 |
| [`expand_psv_from_policy`](expand_psv_from_policy.md) | 基本・拡張 plane 形式と stm-tokens-v1 の ONNX 方策で PSV の候補局面を展開し、親の探索木標本マーカーを引き継ぐ |
| [`psv_gate_by_king_zone`](psv_gate_by_king_zone.md) | 入玉条件による score 合成と行対応 mask の生成 |
| [`psv_dual_label`](psv_dual_label.md) | 通常・dual-label PSV と score / mask sidecar の相互変換、複数の score sidecar の勝率での平均 |
| [`psv_entered`](psv_entered.md) | 入玉の行の抜き出し、dual-label PSV の作成と入玉の base score の差し替え、`merge-score` による単一ラベルの score 差し替え |
| [`psv_select_by_mask`](psv_select_by_mask.md) | mask の bit 1 に対応する PSV 行を入力順に抽出 |
| [`psv_scatter_by_mask`](psv_scatter_by_mask.md) | compact PSV の score を元 shard の mask 対応行へ反映 |
| [`fix_scores`](fix_scores.md) | 元 PSV を保護して前処理済み PSV の score を復元 |
| [`psv_to_jsonl`](psv_to_jsonl.md) | PSV を確認用 JSONL に変換 |
| [`jsonl_to_psv`](jsonl_to_psv.md) | 自己対局 JSONL から PSV を生成し、破損行を件数付きで除外 |
| [`jsonl_to_kif`](jsonl_to_kif.md) | JSONL から対局者ラベル・先後・終局理由を反映した KIF を局単位で生成 |
| [`psv_to_hcpe3`](psv_to_hcpe3.md) | PSV を cshogi 互換の hcpe3 / hcpe へストリーミング変換 |
| [`psv_to_hcpe3_policy`](psv_to_hcpe3_policy.md) | PSV に ONNX モデルの合法手方策を付けて DL 学習用 HCPE3 へ変換 |
| [`hcpe_to_psv`](hcpe_to_psv.md) | 38 byte hcpe を 40 byte PSV に変換 |
| [`pack_to_psv`](pack_to_psv.md) | GenSfen pack を有界バッチで PSV に変換 |
| [`hcpe3_to_psv`](hcpe3_to_psv.md) | HCPE3 形式の可変長棋譜を局面ごとの PSV に展開 |
| [`hcpe3_to_dl_rows`](hcpe3_to_dl_rows.md) | HCPE3 の棋譜を訪問数付きの DL 学習行に展開。反復・詰み評価の末尾・最大手数終局・非合法対局の除外と、勝敗・局面評価の混合、補助の教師 (相手の次の手・終局までの手数・終局理由) の追加を指定可能 |
| [`psv_to_dl_rows`](psv_to_dl_rows.md) | PSV を DL 学習行に展開。ONNX の方策付けと HCPE3 保存を選択可。GPU メモリ上限は任意 |
| [`hcpe3_fit_eval_scale`](hcpe3_fit_eval_scale.md) | HCPE3 原本別に評価値から勝率への尺度を推定 |
| [`relabel_hcpe3`](relabel_hcpe3.md) | HCPE3 の詰み評価を保持し、訪問分布と有限の評価値にモデルの推論結果を混合 |
| [`hcpe3_duplicate_stats`](hcpe3_duplicate_stats.md) | HCPE3 の学習行について、同一局面の重複率と勝敗・最多訪問手・評価値の食い違いを系列別・手数帯別に集計。`--conflict-rates` で各範囲内の衝突率を追加 |
| [`migrate_psv_move16`](migrate_psv_move16.md) | 旧リポジトリ形式の move16 を YaneuraOu 形式に移行 |
| [`psv_dedup`](psv_dedup.md) | 64 bit hash 集合で重複除去。メモリは件数比例、hash 衝突の可能性あり |
| [`psv_dedup_bloom`](psv_dedup_bloom.md) | 固定サイズ Bloom filter による近似重複除去・差分抽出 |
| [`psv_dedup_partition`](psv_dedup_partition.md) | ディスク分割による exact 重複除去と任意の fused shuffle。reference の有無で入力を 2 つに分けることもできる |
| [`psv_dedup_check`](psv_dedup_check.md) | 重複率を集計。hash 集合または固定サイズ近似テーブルを使用 |

## 対局・棋譜・外部連携

| ツール | 用途 |
|---|---|
| [`tournament`](tournament.md) | 先後固定の単局・棋譜履歴を引き継ぐ継ぎ指し、複数エンジンの総当たり・先後交換対局、worker ごとのエンジン常駐上限（既定 2 本）、SPRT (境界到達後も開始済みペアを完結し、停止時の判定を meta.json に保存)、動的制御、開始局面ファイルの動的読み直しと均一巡回、NPS 時計補正・Linux NUMA 固定・engine 別 ponder（的中時の PV 検査）、対局中・`new_game` の `info string Error:` は対局エラーとして再試行し、起動・初期化時は大会を停止、エンジンの入れ替え時と worker の正常終了時に終了状態を検証。終局の ponder を回収できず退役する場合は、未回収のエンジンが強制終了処理より前に非ゼロまたはシグナルで終了したと確認できたときに run を無効化（利用者の中断時と Windows の Ctrl-C 相当コードだけの場合を除く） |
| [`analyze_selfplay`](analyze_selfplay.md) | 対局 JSONL の勝率・Elo・SPRT・開始局面別成績（result の局面・名前にも対応）と、起動時のページ種別を集計 |
| [`floodgate_record`](floodgate_record.md) | csa_client の対局ログから先後別・相手別成績と NPS を集計 |
| [`floodgate_pipeline`](floodgate_pipeline.md) | Floodgate 棋譜の取得、128 棋譜ずつの局面抽出、live mirror |
| [`kifu_player`](kifu_player.md) | PSV / JSONL / CSA の再生・検索・追記監視を行う TUI。JSONL の時間切れの行は記録されたエンジン応答を表示 |
| [`kifu_publish`](kifu_publish.md) | JSONL / CSA / KIF とイベント情報を棋譜サーバーへ公開。KIF は開始局面の局面図にも対応 |

## 性能計測・NNUE 診断・ラベル評価

| ツール | 用途 |
|---|---|
| [`benchmark`](benchmark.md) | 内部 API または外部 USI の探索量・時間・NPS を計測 |
| [`bench_nnue_eval`](bench_nnue_eval.md) | 固定・巡回局面の NNUE eval / refresh と、QA・Threat を反映した LayerStacks の dense 部を計測（`ls_bucket=` 自動適用、最大 3 軸・64 bucket、PSQT 付きは最大 32 bucket） |
| [`search_only_ab`](search_only_ab.md) | 固定時間・固定訪問数の探索 A/B、DL の推論統計、Linux perf / Windows ETW の計測。固定訪問数または DL 統計の指定時は初期化エラーで停止 |
| [`dl_accuracy`](dl_accuracy.md) | PSV と ONNX から方策・価値の一致率を完全 batch と全行で集計し、学習 PSV との重複行数も照合可能 |
| [`mate_bench`](mate_bench.md) | df-pn 詰み探索の正解・探索量・時間を集計。最短手順 (詰将棋ルール / 全応手) と作意手数との照合、変長駒余りの候補の検出 (`--check-leftover`) |
| [`compare_nodes`](compare_nodes.md) | 2 エンジンの深度別ノード数を比較。`--strict` で score・PV・bestmove の乖離、未完了・欠損もエラー判定 |
| [`compare_eval_nnue`](compare_eval_nnue.md) | PSV をサンプリングして NNUE の静的評価・探索スコアを比較 |
| [`eval_sfens`](eval_sfens.md) | SFEN 局面集の静的評価、生スコアの出力、QA・Threat を反映した中間層の診断（`ls_bucket=` 自動適用、最大 3 軸・64 bucket、PSQT 付きは最大 32 bucket、専用 edition で LayerStacks-DenseConcat の FT 幅 1536 / 2304 / 4096 / 6144 / 8192 / 12288 に対応） |
| [`nnue_saturation`](nnue_saturation.md) | LayerStacks / LayerStacks-DenseConcat の活性飽和率と bucket 分布を計測（FT 飽和は net の QA を参照、`ls_bucket=` 自動適用、最大 3 軸・64 bucket、PSQT 付きは最大 32 bucket） |
| [`verify_nnue_accumulator`](verify_nnue_accumulator.md) | NNUE の差分更新と再計算の一致を検証（LayerStacks 最大 64 bucket（PSQT 付きは最大 32）） |
| [`dump_effect_bucket_golden`](dump_effect_bucket_golden.md) | effect bucket の active index を設定別に dump |
| [`prepack_nnue`](prepack_nnue.md) | LayerStacks FT を事前展開して共有読み込み用コンテナを生成 |
| [`resize_nnue_threat`](resize_nnue_threat.md) | Threat を部分幅に縮小し、任意の seed で乱数化 |
| [`permute_nnue_ft`](permute_nnue_ft.md) | LayerStacks の FT と L1 列を評価値を保って並べ替え |
| [`extract_bench_positions`](extract_bench_positions.md) | CSA / 自己対局 JSONL からラベル品質測定用の局面を抽出 |
| [`label_bench_positions`](label_bench_positions.md) | ベンチ局面へ深い NNUE 探索の評価ラベルを付与 |
| [`label_bench_dl`](label_bench_dl.md) | ベンチ局面へ基本 plane / token ONNX の静的評価を付与 |
| [`yardstick_label`](yardstick_label.md) | held-out hcpe の保存教師値を保持し、labeler の評価ラベルを付与 |
| [`yardstick_score`](yardstick_score.md) | ラベルの WDL logloss・相関・基準との一致を採点 |
| [`ek_testset`](ek_testset.md) | held-out CSA から入玉評価テストセットを構築・採点 |
| [`nyugyoku_metrics`](nyugyoku_metrics.md) | 入玉・詰みの距離と静的評価の順序一致を採点 |

## 定跡

| ツール | 用途 |
|---|---|
| [`book_from_csa`](book_from_csa.md) | CSA 棋譜から即指し・レート・勝敗で絞ったテキスト定跡を生成 (`--book-of` で片方の手番の定跡が続く間の両者の手) |
| [`book_kachi_label`](book_kachi_label.md) | CSA の宣言勝ち決着率を定跡の候補手へ付与 |
| [`book_prepwalk`](book_prepwalk.md) | 相手の準備を自分の定跡で辿り、出口と準備の残り手数を集計 |
| [`book_rescore`](book_rescore.md) | 候補手を USI / ONNX で評価し、明示モデルの内容指紋で再開を検査 |
| [`book_extend`](book_extend.md) | USI bestmove を count=0 で候補集合へ追加し、明示モデルの内容指紋で再開を検査 |
| [`book_option_check`](book_option_check.md) | 対局の定跡オプション (評価値の下限・depth 下限・千日手の値) で定跡が発動しない局面と、過去の局面へ戻っても定跡が選びうる手を配備の前に数える |
| [`book_backprop`](book_backprop.md) | 千日手・連続王手を考慮した後退解析で評価値を逆伝播 (反転キーで合流した局面も向きごとに循環の保証を検査) |
| [`book_mine`](book_mine.md) | 出口から木の計画を作り、元データとの手順照合・各出口の処置を表に出す [`master exit-report`](book_mine.md#master-exit-report-版ごとの出口の報告) (`--own-alts` は代替手の直後の相手の手番を根にする)・混在条件の tree 台帳 (読み込み時に指紋の再計算・同じ指紋の設定一致を検査し、スキップ件数を指紋別に表示、取り込み元の指紋を列挙)・複数台の未完了の木を最新の walk で再採点する `tree queue-review --rerank-table / --rerank-out` (受付行の `group` の木を最小の priority にそろえる、`--add` の新しい木も同じ物差しで採点して `<prefix>_rerank-add.jsonl` に出す、対象の own ごとの walk 表が必須、元データは段ごとに最大 16 回逐次読み、更新行は `--hold-out`・`--plan-out` と併用不可、`--rerank-tiers` で id・区分・今の priority の段の表を当てて priority と group を決める、名前を変えて移した写し (同じ根・同じ own) のある木の hold は外さない)・NOT_READY の続きの候補 `tree queue-review --not-ready-out / --not-ready-table` (`--not-ready-sent` で直前の送信 id を除外、計画と続きに同じ id が出る併用は出力前にエラー)・受付を送る行で置き換えた (NOT_READY の続きも含む) 木ごとの累積の帯 `tree queue-review --band-per-tree`・group ごとに締めまでに読み切る見込みの表 `tree queue-review --group-table`・複数台の残りと未着手の根を分類し、移動・新規追加・手順足し込みの計画 (`<prefix>_plan.tsv` と台別 JSONL) を出す `tree queue-review --plan-out` (台に入るかは priority の帯の量で判定し、移し先は台全体の比 `--move-max-ratio` と帯の読み終わり時間 `--move-band-factor` (既定で有効) で上限を付け、進みの記録の無い台は受付の木を未着手として数え、帯ごとの読み終わり時間 `<prefix>_bands.tsv`、急ぎの帯の偏りを均す `--balance-priority`/`--balance-hours`、重みが確定する own の止まりだけを reach-low にし、重複 ID は最大 8 件と総数)・自己対局の定跡出口から、起点・根ごとに先手全勝を除いて木のキューと既存の木への不足手順の更新行 (`--update-out`、元ファイルと追加本数の TSV は `--update-sources`) を作る `tree seeds` (`--sweep-loser` で先手全勝の起点も全敗した後手側だけを early と同じ優先度で採用) (`--exclude-queue` は受付順。同一 id の `game` は初出順で重複なく統合し、他の欄は最後の行を使用。`tree enqueue --from` は入力内の重複 id を追記前に拒否し、受付済み id の差し替えは許可。根は局数と最大 8 件の ID 見本、手順は局数で集計)・定跡の展開・借用 (借りる定跡は `.db` / `.ybb`。元データの先も辿る `borrow cut --master-exit follow`・上限停止点を読まない `--cap-exit skip`・根をまたいで展開を共有する `--shared`・指定した出口へ至る手順だけを残す `borrow cut --keep-exits`・切り出しの読む局面を台の速さの比で重ならないように分ける `borrow cut --parts`・確認点の印を差によらず付ける `borrow value --mark-all`・直接のキーだけで引く定跡として反転キーの合流で止めない `borrow value --direct-lookup`。相手の定跡を先に引き無い局面だけ頻度で指す `master walk --opp-book-first`。木の循環の値を先後別に付ける `tree` の `draw_black` / `draw_white`。`borrow cut` は既定で出口だけを読み、`borrow value` は両手番の手を値で main・alt・bench に分けて `source=ext`・`lineage=book:<ファイル名>@<sha256 の先頭 8 文字>` で元データに登録。登録する値と main・alt・bench は、全部の根の手を元データ全体で `master audit` と同じ規則で伝播し直した値で選ぶ)・木からの登録 (`tree register`: `borrow value` と同じく `tree:K` は行き先の残り段数 + 1、schema 省略時の置換対象 source は `read`・`ext`、`--replace-curated` で curated の局面の main も替え、`--skip-keys <FILE>` で指定局面と反転キーの局面を除外する。`--bench-expanded` で木の中で先を読んだ手を、`--bench-single` で 直接の読みの手と木の中で先を確かめられない手を、差が `--alt-gap` 以上でも bench で残す。`--auto-skip-flip <OUT>` で登録後に `master cycles` と同じ伝播の反転キーの合流を確かめ、止まるなら最初に木ごとに独立に除く局面を探す (`--auto-skip-flip-jobs <N>`、既定 4、1 以上)。対局で定跡を直接のキーだけで引くなら、`master cycles`・`master rejoin` の `--direct-lookup` で反転キーの合流では止めずに解ける (確かめなかった局面は `--direct-lookup-table` に出す)。その後は木の組み合わせで止まる分を全部の木の局面から並列に絞って (通らないときだけ木の組と局面の ddmin) 除く局面に足し、通るまで (`--auto-skip-flip-rounds`、既定 10 回、木ごとの段は数えない) メモリの上で繰り返して足した局面を OUT に書く。main を替える前に登録後の元データを `master audit` と同じ伝播で解き、元の main が木の 1 位を `--keep-line` (既定 20) 以上上回り、その値が `--keep-min-depth` (既定 1) 局面以上先の読みから来ていれば替えずに食い違いの一覧に `reason=keep` で値・段数・差を出す。`--switch-rule propagated` では木の 1 位の値が手の先の局面から来て元の main を上回れば替え、木の 1 位が 直接の読みなら替えずに `reason=keep` に回してその手を伸ばす木の行 `--single-enqueue-out` を出す (行に `--walk-table` の辿りの重み・下限 `--single-min-weight`・重みの帯ごとの priority `--single-priority-band` を付けられる)。合流を含む子からの伝播で値の由来を判定、複数台帳との lock なしの照合 (serve の稼働中も可)、読みの条件が 1 つに決まらない木は `cond` を手ごとに書く (直接の読みの手は局面の読みの条件、先を読んだ手は行き先から辿れる読みが同じ条件ならその名前・違えば `mixed`)、値が同じなら既知の条件を保持)・登録していない読み終わった木の一覧 (`tree inventory`: 根の下の `registration_status.json` を持つ出力先を集め、登録済みの一覧は実体のパスで照合し、`--excluded-readings` は key・nodes・sec が全部一致する読みを持つ木だけを外し (一覧は一定の件数ずつ表に載せ、木の読みは一時ファイルに並べて照合するのでメモリは行数に比例しない)、id・own・世代と内容が同じ写しは `registered-copy`・`duplicate` にして候補から外し、全部の出力先の判定と理由を TSV に出す)・元データの行の追加と置換 (`master add`: curated も全列置換、source 集計は schema 順、`--line` で平手の手順から固定の main を追加)・読みからの追加候補と報告 (`master add-reads`: 読みごとの先頭値との平均差と `--alt-gap` で main・alt・bench を決め、読みの値・ノード数・値の由来が同じときだけ既知の条件を保持。読みの値・ノード数・値の由来・役割・tier の変更がある既存行だけを差分に出し、末尾と同じ注記の追記を省略。メモリは読み・候補・報告の量に比例)・元データからの書き出し (`master export`: DB・2 種のプリセット・注釈、13 列の元データ・schema の語彙検査・version 2 注釈 (schema の `conditions` と `--journal` の条件別探索深さ `depths`、取り込んだ tree 台帳の行も照合)、読みの集計 (定跡に無い局面の読みは保持しない)、出力失敗時の復元)・注目の線と DONE の木を合わせたビュアー用定跡 (`master line-db`: main・alt と木を再帰的に合成し、replace で伝播)・出口の値で絞った変化つき UTF-8 KIF ([`master kif-tree`](book_mine.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す): 手数を除いた SFEN 順の定跡をファイル上で二分探索し、同じ局面の同じ手は最高値の行を採用。相手番では行き先に定跡手がある手を辿り、`--include-unexpanded-replies` で未展開の応手も出口に含める)・DB の差分 (`master diff`)・序盤の main の替わりを継続手数で hold / replace に分類して一覧にし、hold だけを戻す (`master hold-early --continuation` (audit と共通の `--deep-opp-freq <PATH>`・`--deep-min-games <N>` (既定 3) で頻出する相手の全応手の最短継続を判定)・`--hold-keys` で指定局面を優先して保留。hold の継続が足りない枝の途切れた局面と理由・手順の一覧 `--cuts-out` と、そこを根にした木のキューの行 `--cuts-enqueue-out` (同じ局面・同じ側は 1 行、`--cuts-exclude-queue` で walk と同じ除外))・元データの全件検査 (`master validate`、main・alt に成れる角・飛・歩の不成があれば誤り)・書き出した定跡とプリセットの検査 (`master check`)・監査 (main・alt の成れる角・飛・歩の不成を record にして main を選び直し (`tree register` も同じ、`borrow value` は外部定跡の手から外す)、main の点検と置換 (main と 1 位は同値の -1 補正を戻した値で比べ、同値なら main を保つ。千日手の値の既定は先手 -70 / 後手 70。`--opp-records` で相手の record も、`--opp-bench` で相手の bench も伝播に使い、反転した局面へは辺を張らない。既定の点検と反駁出力では record・bench の全列を保持せず、局面キーと手は重複検査に使う。重みの辿りに大きい定跡も使う `--opp-book` (rejoin と共通、walk と同じ割り振り)・`master audit --apply --since TAG`・`--schema`・両方の main の継続手数で線未満も対象にする `--deep-plies`: 伸ばした手だけ main に替え、読みの値は保持。線の代わりに値の出どころで決める `--switch-rule propagated` (1 位が手の先の局面から来れば main の値の出所によらず差が 1 でも替え、1 位が 直接の読みなら替えずにその局面を根にその手を `game` に入れた木の行 `--single-enqueue-out`、`--exclude-queue` はその手を `game` で指す木かその手の先を根にした木で除く、行に `--walk-table` の辿りの重み・下限 `--single-min-weight`・重みの帯ごとの priority `--single-priority-band` を付けられる)。`--replace-curated` で curated の局面も置換、`--demote-alts` (`--demote-line` は既定 100、点検・main 置換の `--line` は既定 40。curated を保護し、main の置換・控えの復帰・合流手の追加・main の選び直しの後に、伝播した手と main の補正前の値を基準に降格) で悪い alt を bench (控え) にし、`--revive-bench` で値が `--bad-eval` より大きく基準との差が `--demote-line` (既定 100) 未満の控えを alt に戻し、main・alt の無い局面では値のある控えの 1 位を値によらず main に、残りを alt にしてから伝播する。`--out-db` の depth の列は値の出所 (1 は読みの値、2 は伝播)、`--out-db` には読みの値の無い bench の手 (合流手の行など) も伝播のグラフに入って値が付けば載せる。控え自身の source 保護を適用し、`borrow value` は復帰させない。bench は record と同じく DB に -30000 で残し、プリセットから除く。元データに無い相手の手番の局面を補う `--fill-replies` と、読みの値のある手の行き先を補って読みの値と定跡の応手の先の値の悪い方を取る `--bridge-replies` (悪くなった main の表 `--bridge-table`・main を伸ばす木のキュー `--bridge-enqueue-out` (既存キューによる除外、到達重みの並べ替え可))。`--fill-replies` は `--apply`・`--demote-alts`・`--revive-bench` と併用不可、`--bridge-replies` は併用でき、補う伝播は反転した局面へ辺を張らない)・反駁・再合流・循環を塞ぐ手。外す手の数が最小の組、外してよい手の制限つき。外してよい手だけで塞げなければ、局面を消さずに循環へ入る手を `--entry-depth` 段まで上へたどって record にし (curated の手を除く、親の main は値の一番高い手に替える)、それでも塞げなければ書き換えずに止まる `master cycles`)・読み始める局面と重みの辿り ([`master walk`](book_mine.md#master-walk-自分が読み始める局面と重み)、`--own-alts` と `--own-main-share` で自分の alt にも重みを配分: 根の手数・既存の木によるキューの絞り込み、読み条件の指定、`--opp-records` で強い対局が止まりの局面とその 10・20 手前に着いた局数・得点・勝敗の列)・main 対 main で定跡が切れる局面と理由・そこを根にした own=bw の木の行 (`master main-line`: 指定手順の後からも直接キーで辿れ、反転キーでだけある局面も切れ目。伝播値つき KIF を出力)・版ごとの出口の報告 (`master exit-report`: walk の止まり・bridge・rejoin を分類し、受付の木を照合。 `--own-alts` で walk の止まりの局面も含めて自分の代替手を報告し、着手直後に相手の合法手があり、除外されない経路に未決着の alt がある根を積む。`--exclude-through` で指定局面を通る出口を積み荷から除外。out・rare・max の出口から元データの一本道を辿り、目標に届く木の出口を有望と未決着に分ける。`--settle-run` は一本道の末尾で同符号かつ絶対値が `--settle-cp` 以上となる連続局面数 (1〜10、既定 1)。`--stop-run` は積む木の打ち切りに必要な連続局面数 (1〜10、省略時は受付の既定)。元データの行が無い未決着の末端まで続く場合は、積み荷の根をそこへ移し、出口と続きの先の受付を照合する。局面の番号は全部の節で「何手目」= その局面で次に指す手の番号 (先手番は奇数、後手番は偶数) で、表は `ply` の代わりに局面の手番 `turn` と `move_number` の列を持ち、偶奇か手順の手数が合わなければエラー。rejoin の節は walk の表から取った手順と受付つき)・外部定跡と食い違う局面 (`master opp-book-diff`: walk と同じ辿りの RAMU の手番の局面で、main の伝播の値と外部定跡の値の差・定跡が切れる所・外部定跡の続き・受付の照合、切れた所を根にした木のキューの行)・戦型の候補の比較 (`master opening-report`: 候補ごとに RAMU の手番の決めた局面の手を替えて walk と同じく辿り、出口の値・確度・強い対局の実績・危ない局面を通る重み・分岐の後の相手の手の表。報告の局面の番号は `master exit-report` と同じ「何手目」)・元データの出口の分類とキュー化 (`master exits`: 層ごとの外部ソート・到達済みキーのマージで探索と整列のメモリを制限) と、キュー・台帳を使う並列探索 (計算量に上限のある任意の先読みと USI stop による横取り、読みかけの局面の途中の上位の手で子を先に読む `--speculate-at` と、その先読みを優先度の高い木で本来の読みより先に配る `--speculate-priority`。すべての読み条件を元の設定のまま共有し、自条件が無い局面はノード上限・PV 行数・指紋で決定的に選び、再取り込みは同値行を追記しない。`borrow value` も読みごとに条件を保持し、自身の読みのノード上限を優先し、読みの無い途中局面には相手番も経由して合流後の最善手の子の上限を伝播。木ごとに `opts.multipv` / `opts.nodes` と `require_condition` を指定可。稼働中の `tree serve` にも `state/import/` で台帳を取り込める (ディスクのバケットで検査のメモリを制限、`--imported-journal` で取り込んだ行をエンジンが読んだ行と別のファイルに書ける)。`serve --pending-secs` で、木が要求していて読みがまだ無い局面を `tree enqueue` の `roots` に渡せる形で書き出せる (大きな木を複数の serve で読むため)。別のマシンの台帳の取り込みは、`--offsets` で差分を再開でき、差分の同じ条件・局面・値の行は先読みの印を引き継いで集約する。宛先と競合する行、または差分内に複数の値を持つ条件・局面があるときだけソースの先行範囲を一度走査して内部の食い違いを除く。値の違う重複を拒否するか、取り込み先の値を残して一覧に出すかを選べる。開発者向けに、台帳の読みだけで serve の配り方を流して worker の空きを見積もる模擬テストあり) |
| [`book_mine master slice`](book_mine.md#master-slice-で注目の線を-json-に書き出す) | 研究ノートに取り込む定跡の木を、合流と循環を除き、候補手・評価値・条件・出所つきの JSON に切り出す |
| [`book_mine tree lines`](book_mine.md#tree-lines-延長線と実戦手の打ち切り理由) | DONE の木の延長線と伝播後の最善手の違い、実戦の祖先への千日手を含む最善手順と停止理由を TSV に出す (理由 `stop` は木の `stop`・`stop_run` の規則で止めた局面。`--stop-run` は保存値が無い出力のときの連続数) |
| [`book_mine tree status`](book_mine.md#tree-status-複数の台の進みと-idle-までの時間) | 複数のserveの進み・1 engine と全 worker の NPS・NOT_READYの終了件数、(id, own) の重複を除いたDONEの実績による残りとidleまでの時間 |

## SPSA・パラメータ

| ツール | 用途 |
|---|---|
| [`spsa`](spsa.md) | 永続エンジンプールで同期 / 非同期 SPSA を実行し、途中再開。非同期では対局を別の機械の worker に任せられる (`--remote-worker`)。run-dir の写しが resume できるかの照合 (`--verify-resume`) |
| [`spsa_main_effects`](spsa_main_effects.md) | `spsa --dispatch async` の記録から、摂動した各 param の主効果と区間を回帰で求める (学習率 0 の測定用) |
| [`spsa_param_diff`](spsa_param_diff.md) | SPSA パラメータと既定値・履歴の差を集計 |
| [`generate_spsa_params`](generate_spsa_params.md) | 探索パラメータの既定値から c_end / r_end 形式の params を生成 |
| [`generate_net_spsa_params`](generate_net_spsa_params.md) | LayerStacks の重み delta 用 SPSA params を生成 |
| [`apply_net_spsa_params`](apply_net_spsa_params.md) | 重み delta を NNUE へ反映し、読み戻しと SHA-256 を検証 |
| [`yo_to_rshogi_params`](yo_to_rshogi_params.md) | YaneuraOu の値を rshogi 形式の params に変換 |
| [`rshogi_to_yo_params`](rshogi_to_yo_params.md) | マッピングを使って rshogi の params を YaneuraOu 形式に変換 |
| [`build_param_mapping`](build_param_mapping.md) | YO と rshogi の params ペアからマッピング候補 TOML を生成 |
| [`check_param_mapping`](check_param_mapping.md) | マッピング表・params ペア・YO の USI option を照合 |
| [`spsa_stats_to_plot_csv`](spsa_stats_to_plot_csv.md) | 同期 / 非同期 SPSA の統計を描画用 CSV に変換 |
| [`spsa_test_engine`](../src/bin/spsa_test_engine.rs) | SPSA の検証用 USI エンジン（実験用エンジンではありません） |

## 形式・運用の共通資料

- [PSV 処理の選び方](pack_tools.md)、[教師データの追加パイプライン](training_data_pipeline.md)。
- [HCPE の形式](hcpe-format.md)、[LayerStacks のヘッダ routing・進行度係数・bucket 数の警告](nnue-routing.md)。
- [SPSA の運用手順](spsa_runbook.md)、[コマンド例集](../examples/README.md)。
- GUI やスクリプトから子プロセスとして呼ぶための入口（引数定義・引数だけの検証・状態ファイル・停止要求ファイル）は
  [ほかのプログラムからツールを呼ぶ](job-interface.md)。
  教師データの加工と集計では `psv_dedup`・`validate_psv`・`psv_profile`・`merge_psv`・`split_psv`・
  `filter_teacher_data`・`preprocess_psv`・`analyze_selfplay` が対応しています。
- CSA 接続は別 crate の [csa_client](../../rshogi-csa-client/examples/README.md) を使います。
- CSA の未決結果・SPRT 対象の制約は [analyze_selfplay](analyze_selfplay.md)、
  出力の保護・上書き・再開条件は各ツールの doc を参照してください。

### ラベル評価ツールの出力保護

`yardstick_label`、`label_bench_positions`、`label_bench_dl`、`yardstick_score` は、
出力と読み取り専用資源の同一実体への参照（alias）を拒否します。保護対象は各ツールの
「出力先の保護」に記載しています。出力パス自体が symlink の場合は参照先によらず拒否します。
hardlink と Windows の大小文字違いも検査します。

すべての出力を切り詰めずに開き、開いたファイルの同一性を確認してから既存出力を空にします。
複数出力の後続パスが資源や別出力と衝突する場合、先行する既存出力も保持します。
検査や open に失敗した際、新しく作られた空ファイルが残る場合があります。

この検査はファイルを排他ロックしません。実行中は別プロセスによる資源・出力の変更やパスの差し替えを
避けてください。衝突しない既存出力は上書きされ、切り詰め開始後の I/O エラーや処理中断では復元しません。
完了済みの結果を残すには、実行ごとに別の出力先を指定してください。

元データ間の main の変更・到達手順・応手継続率は [book_mine master main-changes](book_mine.md#master-main-changes-元データの-main-の変更)、台帳の範囲固定・検証結果の再利用は [master export](book_mine.md#master-export-定跡プリセット注釈の書き出し) の `--journal-limit`・`--journal-cache` を参照してください。保存失敗は警告と件数を標準エラーに表示します。
`book_option_check` は `BookMoves=0` も定跡無効と判定します。`psv_dedup_partition` の処理中断後は再開記録があれば `--dedup-only --resume` が使えます。
