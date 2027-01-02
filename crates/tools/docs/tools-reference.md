# rshogi tools リファレンス

ビルドと実行例は [README のクイックスタート](../README.md#クイックスタート) を参照してください。
ツール名から使い方を開けます。「doc なし」のツールはソースコードにリンクしています。

- [教師データの生成・変換・加工](#教師データの生成変換加工)
- [対局・棋譜・外部連携](#対局棋譜外部連携)
- [性能計測・NNUE 診断・ラベル評価](#性能計測nnue-診断ラベル評価)
- [定跡](#定跡)
- [SPSA・パラメータ](#spsaパラメータ)
- [形式・運用の共通資料](#形式運用の共通資料)

## 教師データの生成・変換・加工

### 教師局面と開始局面の生成

| ツール | 用途 |
|---|---|
| [`gensfen`](gensfen.md) | エンジン対局から PSV・pack・HCPE3 の教師を生成し、必要に応じて探索木からも静的評価値つきで局面を採取する。係数を固定したビルドでは探索定数を変更できない |
| [`nnue_mcts_gensfen`](nnue_mcts_gensfen.md) | NNUE または ONNX を使った MCTS 自己対局から候補手と訪問数を HCPE3 に記録する |
| [`nyugyoku_gensfen`](nyugyoku_gensfen.md) | CSA 棋譜から入玉前後の局面を抽出し、`gensfen` の開始局面にする |
| [`select_disagreement_starts`](select_disagreement_starts.md) | 深い探索と DL モデルの評価値の差が大きい局面を自己対局の開始局面に選ぶ |
| [`policy_rollout_psv`](policy_rollout_psv.md) | ONNX モデルの方策で指し進め、静的評価付きの局面を PSV に保存する |
| [`expand_psv_from_policy`](expand_psv_from_policy.md) | ONNX モデルの選択確率がしきい値を超えた各手の次局面を PSV に書き出す |

### 検査・集計・重複除去

| ツール | 用途 |
|---|---|
| [`validate_sfens`](../src/bin/validate_sfens.rs)（doc なし） | SFEN テキストから二歩や玉の欠落などを検出し、正常な行だけを保存できる |
| [`validate_psv`](validate_psv.md) | PSV の局面と勝敗を検査し、正常な行だけを保存できる |
| [`psv_profile`](psv_profile.md) | PSV の手数別に入玉・宣言・勝敗の分布を調べ、棋譜順なら対局ごとの終局も集計する |
| [`psv_dedup_check`](psv_dedup_check.md) | PSV の局面の重複率を調べる。`--table-size` で固定サイズのテーブルを使った近似判定を選べる |
| [`psv_dedup`](psv_dedup.md) | 局面の 64 ビットハッシュごとに最初の行を残す（衝突の可能性あり）。メモリ使用量は異なるハッシュの数に比例する |
| [`psv_dedup_bloom`](psv_dedup_bloom.md) | 一時ディスクを使わず、ブルームフィルタの近似判定で重複を除く。参照データとの差分も抽出できる |
| [`psv_dedup_partition`](psv_dedup_partition.md) | ディスク上で分割し、PackedSfen の完全一致で重複を除く。分割単位のシャッフルや参照データとの一致・不一致別の出力もできる |
| [`hcpe3_duplicate_stats`](hcpe3_duplicate_stats.md) | HCPE3 の学習対象局面で重複と教師ラベルの食い違いを数える |

[重複除去ツールの選び方](pack_tools.md#重複除去ツールの選び方)を参照してください。
`psv_dedup_partition` の再開記録がある場合は、[`--dedup-only --resume` で再開](psv_dedup_partition.md#phase-2-の中断から再開する)できます。

### 前処理・分割・結合

| ツール | 用途 |
|---|---|
| [`filter_teacher_data`](filter_teacher_data.md) | 手数・評価値・王手の有無で PSV を絞り込み、評価値の範囲を制限したり統計を出したりする |
| [`preprocess_psv`](preprocess_psv.md) | PSV の各局面を静止探索の末端局面に置き換え、変わった行を記録できる |
| [`shuffle_psv`](shuffle_psv.md) | PSV のレコードをランダムに並べ替える |
| [`split_psv`](split_psv.md) | 局面数か容量を指定して PSV を連番のファイルに分割する |
| [`merge_psv`](merge_psv.md) | 指定順またはファイル名の連番順に複数の PSV を結合する |
| [`prep_hcpe`](prep_hcpe.md) | HCPE から検証用の局面と重複を除き、シャッフルして分割する |

### 評価値の付け直しと局面の抽出

| ツール | 用途 |
|---|---|
| [`rescore_psv`](rescore_psv.md) | 内蔵 NNUE・深さ指定の探索・外部 USI エンジン・ONNX（値だけの基本 plane・token モデルも可）で PSV を再評価する。評価値だけの出力や子局面の生成もできる |
| [`rescore_hcpe`](rescore_hcpe.md) | 固定深さの NNUE 探索で HCPE の評価値だけを付け直す |
| [`relabel_psv`](relabel_psv.md) | PSV の評価値を勝敗で付け直し、必要に応じて宣言勝ちを反映したり乱択前の局面を除いたりする |
| [`fix_scores`](fix_scores.md) | 前処理済みの PSV に元の PSV の同じ行から評価値を戻す |
| [`psv_dual_label`](psv_dual_label.md) | PSV の評価値の抽出・混合、蒸留用 sidecar の生成、dual-label PSV の生成・分解・検証を行う |
| [`psv_entered`](psv_entered.md) | 入玉局面を抽出し、再評価した値を単一ラベルまたは dual-label PSV に戻す |
| [`psv_gate_by_king_zone`](psv_gate_by_king_zone.md) | 玉の位置と評価値に応じて 2 本の PSV の評価値を使い分けたり、該当行のマスクを作ったりする |
| [`psv_select_by_mask`](psv_select_by_mask.md) | マスクのビットが 1 の PSV 行だけを入力順に抽出する |
| [`psv_scatter_by_mask`](psv_scatter_by_mask.md) | 抽出して再評価した局面の評価値だけを元の PSV の対応行に反映する |

### 棋譜・局面の形式変換

| ツール | 用途 |
|---|---|
| [`jsonl_to_psv`](jsonl_to_psv.md) | JSONL 対局ログから指す前の局面・実着手・評価値・勝敗を PSV にまとめる |
| [`psv_to_jsonl`](psv_to_jsonl.md) | PSV を確認用に 1 行 1 局面の JSONL に変換する |
| [`pack_to_psv`](pack_to_psv.md) | GenSfen の可変長棋譜を 1 手 1 件の PSV に展開する |
| [`hcpe_to_psv`](hcpe_to_psv.md) | 固定長の HCPE を PSV に変換する |
| [`hcpe3_to_psv`](hcpe3_to_psv.md) | HCPE3 の棋譜を再生し、探索した手の局面を PSV に展開する |
| [`psv_to_hcpe3`](psv_to_hcpe3.md) | PSV を実着手だけに確率を割り当てた学習用 HCPE3 または検証用 HCPE に変換する |
| [`psv_to_hcpe3_policy`](psv_to_hcpe3_policy.md) | PSV に ONNX モデルの方策候補を付けて HCPE3 に変換する |
| [`migrate_psv_move16`](migrate_psv_move16.md) | 旧リポジトリ形式の PSV の指し手を YaneuraOu の `move16` 形式に変換する |

### DL 学習用データの作成

| ツール | 用途 |
|---|---|
| [`psv_to_dl_rows`](psv_to_dl_rows.md) | PSV から価値の学習行を作り、ONNX モデルの方策を加えられる。`--phase-timing` で各段の時間を表示。[メモリ使用量](psv_to_dl_rows.md#読み始める位置とメモリ)も参照 |
| [`hcpe3_to_dl_rows`](hcpe3_to_dl_rows.md) | HCPE3 を再生し、候補手ごとの訪問数を含む方策・価値の学習行を作る |
| [`relabel_hcpe3`](relabel_hcpe3.md) | HCPE3 の方策と評価値に ONNX モデルの予測を混ぜる。詰み評価（絶対値が 30,000 以上）は保持する |
| [`hcpe3_fit_eval_scale`](hcpe3_fit_eval_scale.md) | HCPE3 の原本ごとに評価値を期待得点（引き分けは 0.5）に換算する尺度を推定する |

## 対局・棋譜・外部連携

| ツール | 用途 |
|---|---|
| [`tournament`](tournament.md) | USI エンジン同士の対局を並列で実行し、棋力比較や SPRT 検定、棋譜の継ぎ指しを行う |
| [`analyze_selfplay`](analyze_selfplay.md) | JSONL 対局ログから勝敗・Elo・NPS などを集計し、SPRT の事後判定を行う。CSA の単局ログは SPRT 対象外 |
| [`floodgate_record`](floodgate_record.md) | CSA クライアントの JSONL から 1 エンジンの先後別・相手別の成績と NPS を集計する |
| [`floodgate_pipeline`](floodgate_pipeline.md) | Floodgate の棋譜を取得して学習用の SFEN を抽出し、進行中の対局も手元に同期できる |
| [`kifu_player`](kifu_player.md) | 端末で PSV・JSONL・CSA の棋譜を再生し、局面の検索や進行中の対局の追跡を行う |
| [`jsonl_to_kif`](jsonl_to_kif.md) | JSONL 対局ログを対局者名・持ち時間・探索情報・終局理由付きの KIF に 1 局ずつ変換する |
| [`kifu_publish`](kifu_publish.md) | 棋譜と大会情報を rshogi の棋譜サーバーに公開する |

## 性能計測・NNUE 診断・ラベル評価

### 探索と推論の計測

| ツール | 用途 |
|---|---|
| [`benchmark`](benchmark.md) | 内部 API または USI で探索時間・ノード数・NPS と並列効率を測る |
| [`search_only_ab`](search_only_ab.md) | 2 つの USI エンジンを交互に動かし、探索中のノードあたりのサイクル数と命令数を比べる。`--dl-stats` で [DL の推論回数・推論局面数・平均バッチサイズ](search_only_ab.md#dl-エンジンを訪問数で比べる)も比べられる |
| [`compare_nodes`](compare_nodes.md) | 2 つの USI エンジンの深さ別の探索ノード数と、探索終了時の最善手を比べる。`--strict` で評価値・PV の不一致や指定深さへの未到達も検出する |
| [`mate_bench`](mate_bench.md) | 局面集を df-pn で解き、詰み探索の正解数・探索量・時間を測る。詰将棋の作品の余詰・非限定・変同も調べる |
| [`bench_nnue_eval`](bench_nnue_eval.md) | NNUE の推論 1 回あたりの時間を処理別に測る |

### NNUE の診断と変換

| ツール | 用途 |
|---|---|
| [`compare_eval_nnue`](compare_eval_nnue.md) | PSV から抽出した同じ局面で教師と生徒の NNUE の静的評価や探索結果を比べる |
| [`eval_sfens`](eval_sfens.md) | SFEN 局面集から LayerStacks の振り分け先・生の出力・評価値を TSV に出す。DenseConcat は FT の種類・FT 幅・Threat 幅・ThreatProfile の ID に合う edition を使う |
| [`nnue_saturation`](nnue_saturation.md) | LayerStacks の活性が量子化の上限に達した割合を層別・振り分け先別に集計する |
| [`verify_nnue_accumulator`](verify_nnue_accumulator.md) | LayerStacks の差分更新と再計算で評価値が一致するか検証する |
| [`dump_effect_bucket_golden`](dump_effect_bucket_golden.md) | 利きの区分ごとに有効な特徴番号を出力し、学習側の実装と照合できるようにする |
| [`prepack_nnue`](prepack_nnue.md) | LayerStacks の重みを共有読み込み用に展開する |
| [`resize_nnue_threat`](resize_nnue_threat.md) | LayerStacks の Threat の幅を縮めたモデルを作る |
| [`permute_nnue_ft`](permute_nnue_ft.md) | 評価値を保って Feature Transformer と第 1 全結合層の列を並べ替える |

### 教師ラベルとモデルの評価

| ツール | 用途 |
|---|---|
| [`dl_accuracy`](dl_accuracy.md) | ONNX モデルの予測と実着手・勝敗の一致率を測り、学習用 PSV との重複を調べる |
| [`extract_bench_positions`](extract_bench_positions.md) | Floodgate の CSA と自己対局の JSONL から教師ラベルの精度を測る局面を抽出する |
| [`label_bench_positions`](label_bench_positions.md) | 抽出した局面を rshogi で深く探索し、基準となる評価値を付ける |
| [`label_bench_dl`](label_bench_dl.md) | ベンチマーク用の JSONL の各局面に ONNX モデルの静的評価を追記する |
| [`yardstick_label`](yardstick_label.md) | 検証用 HCPE の教師値と勝敗を保ち、NNUE 探索または ONNX の静的評価でラベルを付ける |
| [`yardstick_score`](yardstick_score.md) | ラベルの評価値を勝率に換算し、実際の勝敗や保存した教師値と比べる |
| [`ek_testset`](ek_testset.md) | 検証用の CSA 棋譜から入玉前後の局面を抽出し、NNUE で採点するか HCPE に変換する |
| [`nyugyoku_metrics`](nyugyoku_metrics.md) | 宣言勝ちや詰みに近い局面ほど NNUE が高く評価するかを測る |

## 定跡

| ツール | 用途 |
|---|---|
| [`book_from_csa`](book_from_csa.md) | 平手の CSA 棋譜から序盤の手と回数を集計し、やねうら王形式のテキスト定跡を作る |
| [`book_mine`](book_mine.md) | 定跡が切れる局面を USI エンジンで読んで候補手を追加し、元データを点検して定跡を書き出す。登録と追加では手数と手番の偶奇を検査する。[目的から選ぶ](book_mine.md#目的から選ぶ)。読み中の木の写しと次に読む局面は [--snapshot-root](book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) |
| [`book_mine master main-line`](book_mine.md#master-main-line-main-対-main-で定跡が切れる所) | 本線を辿り、切れ目や循環の打開手を読む木の行を書き出す |
| [`book_mine master game-exits`](book_mine.md#master-game-exits-他者の対局を-main-の線に当てた出口) | 他者の対局を main の線に当て、出口ごとに局数・勝ち・引き分け・負け・定跡の値と評価値、勝敗を誤った局、出口の後に相手が定跡で指し続けた局 (合流を含む)、出口の局面の評価値が良い局 (局ごとの出口の手数付き) を並べる |
| [`book_mine master slice`](book_mine.md#master-slice-で注目の線を-json-に書き出す) | 定跡の木の一部を研究ノート用の JSON に書き出す |
| [`book_mine tree lines`](book_mine.md#tree-lines-延長線と実戦手の打ち切り理由) | 最善手順と停止理由を TSV に書き出す |
| [`book_mine tree estimate`](book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) | 木ごとの条件を指定し、循環を含む木でも局面ごとの作業領域を再利用して評価値を伝播。読み中の木を保存し、`--memo-dir` で判定を再利用。部分登録では台帳の検査結果と条件指定時の写しも再利用。追加読みの回数と、そのうち合流だけで終わった回数も出す |
| [`book_mine tree serve --short-first`](book_mine.md#短い木を先に読む) | 同じ `priority` の木の中で、数局面で終わる短い木を先に読む。短い木とみなす手数は、serve を止めずに `<state>/short-first` で変えられる |
| [`book_mine tree serve`](book_mine-internals.md#読みの途中の上位の手) | 1 億ノードを超える読みで、途中のノード数での上位の手も台帳に残す |
| [`book_mine tree serve`](book_mine.md#複数台での局面予約) | 台帳を交換する複数台で、探索する局面を予約する |
| [`book_mine tree status`](book_mine.md#tree-status-複数の台の進みと-idle-までの時間) | 複数台の進捗と処理が終わるまでの見込み時間を確認する |
| [`book_extend`](book_extend.md) | 定跡の各局面で USI エンジンの最善手が候補にないときだけ追加する |
| [`book_rescore`](book_rescore.md) | 定跡の候補手を USI エンジンの探索または ONNX モデルの静的評価で再評価する |
| [`book_backprop`](book_backprop.md) | 千日手を考慮しながら定跡の評価値を子局面から親局面へ伝える |
| [`book_merge`](book_merge.md) | .db・.ybb の元値を別ファイルに保存し、全体または影響範囲を伝播し直す。評価値のない手は 0 として計算し、その数を出す |
| [`book_kachi_label`](book_kachi_label.md) | CSA 棋譜から定跡の候補手ごとに採択回数と入玉宣言勝ちで終わった回数を数える |
| [`book_prepwalk`](book_prepwalk.md) | 自分の定跡が切れた後に相手の準備が何手残るかを棋譜から調べる |
| [`book_option_check`](book_option_check.md) | 対局の設定で合法な定跡手を選べない局面や過去の局面に戻りうる局面を調べる。`BookMoves=0` なら初手から定跡無効と判定する |

- 実戦棋譜から[元データの抜けを探す](book_mine.md#master-game-gaps-対局の手順と元データの抜け) / [負けた局の崩れまでを定跡につなぐ](book_mine.md#master-game-pave-負けた局の崩れまでを定跡につなぐ)（後者は対局ペアの JSON Lines 専用）
- [外部定跡と比較する](book_mine.md#master-compare-自前の定跡と外部定跡の突き合わせ) / [元データの版ごとに main の変更を調べる](book_mine.md#master-main-changes-元データの-main-の変更)

## SPSA・パラメータ

| ツール | 用途 |
|---|---|
| [`spsa`](spsa.md) | 対局結果から複数の USI パラメータを同時に調整する。中断後の再開や非同期の分散対局に対応し、非同期では [`--resume --verify-resume` で作業先の写しを照合](spsa.md#作業先の写しを照合する)できる |
| [`spsa_main_effects`](spsa_main_effects.md) | 非同期 SPSA の対局から各パラメータの主効果と 95% 区間を推定する。摂動の効果だけを測るには[学習率を 0 にする](spsa.md#摂動だけを掛けて主効果を測る) |
| [`spsa_param_diff`](spsa_param_diff.md) | SPSA の現在値と基準値を比較し、履歴から一度でも値が動いた項目を集計する |
| [`spsa_stats_to_plot_csv`](spsa_stats_to_plot_csv.md) | シード別・集計済み・非同期の SPSA 統計をグラフ用の CSV に変換する |
| [`generate_spsa_params`](generate_spsa_params.md) | rshogi の探索パラメータの既定値から SPSA の初期ファイルを作る |
| [`generate_net_spsa_params`](generate_net_spsa_params.md) | LayerStacks の重みとバイアスの差分を調整する SPSA の初期ファイルを作る |
| [`apply_net_spsa_params`](apply_net_spsa_params.md) | SPSA で調整した重みとバイアスの差分を LayerStacks に反映し、読み戻して検証する |
| [`build_param_mapping`](build_param_mapping.md) | YaneuraOu と rshogi の値の一致や符号反転から探索パラメータの対応表の候補を作る |
| [`check_param_mapping`](check_param_mapping.md) | 対応表の名前、変換前後の値、YaneuraOu が公開する USI オプション名を照合する |
| [`yo_to_rshogi_params`](yo_to_rshogi_params.md) | 対応表を使って YaneuraOu の探索パラメータを rshogi 用に変換する |
| [`rshogi_to_yo_params`](rshogi_to_yo_params.md) | 対応表を使って rshogi の探索パラメータを YaneuraOu 用に変換する |
| [`spsa_test_engine`](../src/bin/spsa_test_engine.rs)（doc なし） | SPSA の統合テストで即投了・無応答・異常終了などを再現する模擬 USI エンジン |

## 形式・運用の共通資料

- [PSV 処理の選び方](pack_tools.md) / [既存の教師データに新しい局面を追加する手順](training_data_pipeline.md) / [HCPE のレコード形式](hcpe-format.md)
- [LayerStacks の振り分けと進行度係数](nnue-routing.md) / [ONNX モデルの入力形式と推論環境](onnx-models.md)
- [SPSA の開始・再開から採用までの手順](spsa_runbook.md) / [コマンド例集](../examples/README.md)
- [GUI やスクリプトからの呼び出しと進捗の取得](job-interface.md) / [対応ツールとオプション](job-interface.md#オプション) / [引数の検証](job-interface.md#引数だけの検証--validate-only) / [停止要求](job-interface.md#停止要求ファイル--job-stop-file-path)
- [CSA 接続クライアント](../../rshogi-csa-client/examples/README.md) / [CSA の未決の対局](analyze_selfplay.md#csa-の未決の対局)を含む場合、`--allow-partial` で有効な対局だけを集計できますが、SPRT は実行できません。

### ラベル評価ツールの出力保護

`yardstick_label`、`label_bench_positions`、`label_bench_dl`、`yardstick_score` は、
出力先が入力ファイルやモデルなどの読み取り専用ファイルと同じ場合、処理を中止します。
保護の対象は各ツールの出力先の保護に関する節で確認できます。ハードリンクや Windows での大文字・小文字の違いも検査します。
出力先自体がシンボリックリンクの場合は、リンク先にかかわらず書き込みません。

すべての出力ファイルを中身を残したまま開き、同じファイルを指していないことを確認してから既存の出力を空にします。
後から開く出力先が読み取り専用ファイルや別の出力先と重なっても、先に開いた既存の出力は残ります。
ファイルを開けなかった場合や検査に失敗した場合、新しく作った空ファイルが残ることがあります。

検査中もファイルを排他ロックしません。実行中は別のプロセスでファイルを変更したりパスを差し替えたりしないでください。
検査に通った既存の出力は上書きされます。ファイルを空にし始めた後に入出力エラーや中断が起きても元に戻せないため、
結果を残すには実行ごとに別の出力先を指定してください。
