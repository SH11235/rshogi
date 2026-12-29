**日本語** | [English](README.en.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-mcts

`rshogi-core` の盤面と `rshogi-dl::Evaluator` を使う MCTS です。推論は evaluator に応じて同期または複数スロットで実行します。GPU を持たない evaluator でも利用できます。

`Search::new(Config)` で探索器を作ります。`Search::run` には局面、開始局面からの `History`、evaluator、時間・simulation 上限、停止フラグを渡します。終了時には、推論エラーの場合も入力局面と履歴を復元します。既定では各 run で木を再構築します。部分木を引き継ぐ場合は各 run の前に `Search::reuse_for_next_run(generation)` を呼び、評価器・推論設定の変更や対局の境界で世代を更新してください。探索上限と結果の訪問数はその run の新規訪問を数えます。併せて `set_next_run_root_visit_limit` を呼ぶと、次回だけ継承込みの根の完了訪問数を制限できます。

合法手の logits に temperature を適用して正規化し、`Q + cpuct * prior * sqrt(parent visits) / (1 + edge visits)` で選択します。未訪問手の Q は 0.5、同点では合法手生成順を維持します。value は現在の手番の勝率で、親への backup では `1-value` を使います。

訪問数は完了した simulation 数です。既定では根の初回評価も一回として数えます。`outgoing_visit_stats` を有効にすると、節点の訪問数と勝率和に、その節点から着手した結果だけを加えます。根で報告する新規訪問数は根の辺の新規訪問数の合計になり、選択時の FPU・Q の分母には仮訪問も入ります。NN 評価数は別に返します。最善手は確定勝ちを優先し、確定負けを避け、それ以外は訪問数と prior の順で選びます。訪問数 0 では最初の合法手を返します。root が内部で引き分けや履歴上の勝ちとなっても、合法手があれば fallback を返します。トライルールでは勝ちとなる玉の移動手を返します。

`History` は開始局面以後の全手順で四回同一局面と連続王手を判定します。`twofold_repetition` は探索の根を含む直近16手に範囲を限り、直近の一致から現在までの王手を調べます。`Config::hand_repetition` による持駒の優劣判定は、根以外の節点で、根より前の対局履歴も含む直近16手を調べます。既定では無効です。葉の値だけに使うか、確定勝敗として親に伝えるかを選べます。

`history_window_repetition` では、非根の葉で手数上限を先に確認し、根より前を含めて4〜16手前を2手刻みで調べます。最初に一致した局面か持駒の優劣で終局を確定します。短手数の詰み判定と df-pn の証明検証でも同じ終局判定を使います。この方式で確定した葉も部分木とともに継承できます。直列探索の `move_path_subtree_reuse` は arena の半容量による制限を外します。直列探索では探索準備の詰め直しに通常の探索予算の半分までを割り当てます。詰め直しを打ち切った木は破棄し、残り時間で新しい木を探索します。このモードの直列探索では、arena が不足した木は次の run へ持ち越しません。

`draw_value_mode` は引き分けの価値を固定 0.5（`Fixed`）、直前の着手者別（`Mover`）、根の手番別（`Root`）から選びます。`Mover` では引き分けを親へ確定結果として伝えず、引き分けにした着手者の設定値を起点に、一手ごとに補数を取って戻します。根そのものが千日手のときは根の手番の設定値を報告します。

arena が上限へ達した場合は、完了した探索結果を返します。最大深さでは既に得た静的 value を使い、総手数の上限では引き分けとします。実行中の backend の forward は強制中断できないため、停止応答は一回の推論時間にも依存します。

設定 `leaf_dfpn_nodes_limit`（既定 0、無効）は、未展開の葉 1 個に使う df-pn のノード数を指定します。葉で不詰を証明した場合とノード数上限に達した場合も通常の推論を続け、部分木には判定の種類と、上限に達したときの予算を引き継ぎます。葉の df-pn はバッチの収集中に直列で走るため、ノード上限を大きくすると収集にかかる時間が伸びます。

根・葉とも、df-pn が詰みを証明したら、置換表を使って攻め手を選び、受け方の全合法応手を詰み上がりまで検証します。各枝で対局履歴を含む千日手（連続王手を含む）、手数上限、入玉宣言・トライ、探索内の同一局面 2 回と持駒の優劣（それぞれ有効時）を確認します。検証の上限は根 16,384 ノード、葉 256 ノードです。枝の復元に失敗した場合、対局ルールにより詰みが成立しない場合、ノード予算と期限の範囲で検証を終えられなかった場合は MCTS の探索を使います。採用した詰みの手数は検証した枝のうち最長のものです。

設定 `leaf_mate_plies`（既定 0、無効）は、根以外の未展開の葉で、推論前に調べる詰みの手数上限です。1・3・5 を指定できます。攻め方の王手と受け方の全合法応手をたどり、詰みを証明した枝すべてで対局ルールを確認します。攻め方が王手されていれば、王手を外す合法な逆王手を調べます。王手されていない残り 1 手の局面では近接王手に基づく `mate_1ply` を使うため、離れた位置からの王手など、一部の詰みを見逃すことがあります。判定が完了した結果は節点に残すので、推論を取り消した葉に再到達しても短手数判定を繰り返しません。葉の df-pn も有効な場合は、短手数判定で詰みが見つからなかった葉に df-pn を使います。

5 手判定では、手数上限まで 5 手以上ある局面で、対局履歴に依存せず盤上の応手で反証できた結果を 64 bit の局面キーで再利用します。枠数は 524,288、エントリの合計は 4 MiB です。共有木ではワーカー全員が探索器の同じ表を使います。同一キーの衝突が起きると詰みを見逃すことがあります。

受け方はまず玉の移動を調べ、必要になった時点で王手駒を取る手と合駒を生成します。詰み探索中の着手は、対局ルールに必要な盤面・持駒・履歴を更新し、NNUE の評価用駒リストと利きマップの更新を省きます。

短手数判定を CPU で測るには `cargo run -j 4 --release -p rshogi-mcts --example short_mate_bench` を実行します。既定の入力は中盤の3局面です。`-- --stdin --derived --history-window-rules --iterations 100 < /path/to/positions.sfen` を追加すると、1行1局面の SFEN から、合法手で2〜6手進めた局面も調べます。`--history-window-rules` は4〜16手前の反復・持駒の優劣を調べ、手数上限を100000に設定します。派生局面では途中の着手を履歴に保持します。詰みの初手と手数は標準出力、呼び出し数と平均時間は標準エラー出力に出ます。計測の範囲は短手数判定で、MCTS や反証キャッシュは含みません。`--positions-only` で同じ入力局面を SFEN として出力できます。

## Leaf batch

`Config { batch_size: 16, ..Config::default() }` で葉をまとめる上限を指定できます (1〜1024)。
既定の1、または evaluator が入力形式と `encoded_batch_capacity` の両方を宣言していない場合は、
従来の scalar loop を使います。backend の最大容量が小さければ、その容量までに制限します。
Rust の `Config` を全 field 指定で構築する場合は `batch_size: 1, max_batch_rows: 0` を加えてください。

`max_batch_rows` は 1 回の推論に渡す入力行数を制限します。0 で無効です。有効時は `batch_size ≥ 2` かつ `prefetch_rows < max_batch_rows ≤ batch_size` が必要です。先読みを含み、穴埋めを除きます。`discard_pending_leaf_collisions` を有効にすると、`batch_size` で試行数を、`max_batch_rows` で入力行数を制限できます。

batch では一つの局面と履歴を葉ごとに undo / truncate して再利用します。未完了の葉を予約し、
完了訪問数と別の整数 inflight を持ちます。PUCT の Q は完了分の平均だけを使い、探索項の
`sqrt(parent visits + parent inflight)` と `1 + edge visits + edge inflight` で予約を考慮します。
同じ未展開 node を二度予約せず、予約で全枝が塞がった場合は部分 batch を直ちに処理します。
根の初回評価は単独で行います。既定の設定では、終局・確定済み・深さ上限の葉を見つけたときも部分 batch を処理します。

直列探索では将来追加する合法手 edge の容量も予約します。既定では全出力の検査が済んでから選択順に展開・backup します。
`immediate_known_leaves` が有効なら終局・確定済み・深さ上限の葉を、`immediate_cache_hits` が有効なら
NN キャッシュに命中した葉を、その場で反映して次の葉を選びます。即時反映で根の結果が確定すると、残りの予約を解放して探索を終えます。
上限は完了分と予約分の合計で守り、結果の visits には完了分だけを報告します。
`discard_pending_leaf_collisions` では推論待ちの葉にも降り、衝突経路を破棄します。仮訪問はその batch の推論完了まで残り、Q の分母にも入ります。衝突、即時反映する既知葉、キャッシュ命中もそれぞれ収集幅の 1 試行として扱います。完了訪問数の予算には衝突破棄分を含めません。
停止・時間上限は葉の収集中と forward の直前に確認します。未開始分は予約を解放して破棄し、
開始済み forward は完了後に全出力を検査して反映します。forward 自体は強制中断しません。

`batch_workspace_bytes()` は木とは別のバッチ作業領域のバイト数を返します。直列探索では、入力・出力、経路、合法手、予約 metadata と、節点・辺の最大容量に応じた inflight 配列を含みます。共有探索では、探索間で保持する推論バッファの容量を返します。allocator の管理領域と evaluator 自身のバッチ・キャッシュ領域は別です。

batch の選択順は scalar と異なり得ます。throughput の改善と探索品質・棋力は別に比較してください。

### 共有木探索

`Config::threads` が 2〜8 のときは、節点ごとの辺を連続した配列に置きます。子の所有スロットは辺と同じ添字の別配列に置き、最初の子を作るときに確保します。この配列も共有木のメモリ上限に含まれます。ワーカーは探索中だけ木を借用します。再利用する場合は探索入口で開始局面・着手列・世代を照合し、選んだ子を根に付け替え、訪問統計と証明を引き継ぎます。明示した `reuse_subtree_max_nodes` と `batch_tree_percent` の判定では、必要な件数まで候補の節点を数えます。

使わなくなった木は解放スレッドに渡します。`Search::clear_shared_tree()` と探索器の破棄でも同じ回収処理を使います。推論エラーや停止の後は完了した統計を保持し、探索ワーカーや進捗コールバックの panic では合流後に木を捨てます。複数の探索器を順に作り直して同じ回収先を使う場合は、同じ `SharedTreeMemory` を `Search::new_with_shared_tree_memory` に渡します。探索器を破棄した後に `SharedTreeMemory::drain()` で回収完了を待てます。最後のハンドルを `shutdown()` に渡すと、キューを閉じて解放スレッドの終了まで待ちます。

`tree_memory_mb` は、共有探索では現役と解放待ちを合わせた節点・辺の上限（MiB）です。0 は搭載メモリの半分を使い、認識した Linux の cgroup 制限がそれより小さければその半分、メモリ量を取得できなければ 4096 MiB になります。直列探索では arena の容量を指定し、0 は 4096 MiB です。共有木が上限に達した手では展開を止め、完了した探索結果を返します。`SearchResult::shared_memory_limit` と `Search::shared_tree_memory_stats()` で停止理由・確保バイト・解放待ちを確認できます。直列探索では `memory_full` と `hashfull` が arena の状態を報告します。

### GPU を使わない固定訪問ベンチ

`dl_search_bench` は DL USI の探索を固定訪問数または外部停止で計測します。`default` は USI の既定の探索設定を使い、`dual-slot-batch` は batch 幅 128・推論スロット 2・951 MiB の FullPolicy キャッシュ・葉の 5 手詰み判定を使います。USI 側の根 df-pn と表示処理は計測対象外です。

```sh
CARGO_TARGET_DIR=target/dl-search-profiling \
RUSTFLAGS="-C target-cpu=native -C force-frame-pointers=yes" \
cargo build -j 4 --profile production-profiling -p rshogi-mcts --example dl_search_bench --features onnx

bench=target/dl-search-profiling/production-profiling/examples/dl_search_bench
"$bench" default 2048
"$bench" dual-slot-batch 12000 2
"$bench" dual-slot-batch 8000 3 middle --threads 2 --worker-batches 1 --delay-ms 3
"$bench" dual-slot-batch 12000 2 --positions /path/to/positions.sfen
"$bench" dual-slot-batch 10000000 1 --positions /path/to/positions.sfen --threads 2 --slots 4 \
  --delay-ms 8 --stop-ms 2000 --progress-ms 100
ORT_DYLIB_PATH=/path/to/libonnxruntime.so \
  "$bench" dual-slot-batch 1024 1 --positions /path/to/positions.sfen --model /path/to/model.onnx
perf record -e cycles:u -g -o target/dl-search-profiling/perf.data -- "$bench" dual-slot-batch 50000 3
perf report --stdio -i target/dl-search-profiling/perf.data
```

引数は設定、訪問上限、局面ごとの繰り返し回数の順です。その後に組み込みの局面名（`hirate`、`middle`、`tactical`、`drops`）か、`--positions` で 1 行 1 SFEN のファイルを指定できます。`--model` を省くと basic 入力から決定的な値と logits を返します。`--model` には CPU の ONNX Runtime を使い、推論と出力検査・コピーも実行します。このオプションにはビルド時に `--features onnx` が必要です。

各局面の計測前に 1 訪問で作業領域を準備します。毎回木を作り直し、キャッシュはプロセス内で保持するため、同じ局面順・繰り返し回数で比較してください。`--threads` は探索ワーカー数、`--worker-batches` は共有木の各ワーカーが持つ batch 数（1〜2、既定は 2）、`--slots` は推論スロット数、`--cache-mib` はキャッシュの上限、`--prefetch-rows` は共有木で各 batch の先読み用に確保する行数（既定は 0）です。`--delay-ms` は模擬推論 1 回の所要時間で、予測値の生成時間を含みます（生成時間がこれを超える場合は待ちません）。`--stop-ms` は指定した時間で停止を要求し、`stop_ms` に探索が返るまでの時間を表示します。`--progress-ms` で探索中の読み筋の生成間隔を設定できます。
`visits/s` は推論待ちと終了処理を含みます。Linux の `process_cpu_us/visit` は探索と推論を含む全スレッドの CPU 時間です。衝突の回数、ロックの待ち回数と合計時間は同じ行に、共有木の投入待ちと完了通知から回収までのバッチ当たりの平均時間は `handoff` 行に出ます。同じ行の `max_pending_leaves` は推論が必要な未反映の葉の最大数（収集中も含む）、`prefetched_rows` は推論に加えた先読みの行数です。この計測のため、bench では葉ごとに共有カウンターを更新します。`cache_hits`、`nn_rows`、`nn_batches` で、キャッシュ利用状況とバックエンドへ渡した行数・呼び出し数を確認できます。`--tree-mib` で木の容量を指定でき、共有探索では `shared_tree` 行に使用中と回収待ちのバイト数、最も古い回収待ちの経過時間、上限による停止の有無が出ます。最善手・勝率のビット列・PV・根の全訪問分布は `result` 行に出ます。

直列の batch 探索は作業領域を作るときに、木の上限まで訪問予約と blocked フラグの容量を確保します。
同期 batch と複数推論スロットのどちらでも、実際に追加された節点・辺の範囲を順次初期化します。
`batch_workspace_bytes()` は予約済みの容量を含みます。
