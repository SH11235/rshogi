# rshogi-mcts

`rshogi-core` の盤面と `rshogi-dl::Evaluator` を使う、単一 worker・同期推論の MCTS です。GPU を持たない evaluator でも利用できます。

`Search::new(Config)` で node / edge arena と探索用 buffer を確保します。`Search::run` には局面、開始局面からの `History`、evaluator、時間・simulation 上限、停止フラグを渡します。終了時には、推論エラーの場合も入力局面と履歴を復元します。既定では各 run で木を再構築します。部分木を引き継ぐ場合は各 run の前に `Search::reuse_for_next_run(generation)` を呼び、評価器・推論設定の変更や対局の境界で世代を更新してください。探索上限と結果の訪問数はその run の新規訪問を数えます。

合法手の logits に temperature を適用して正規化し、`Q + cpuct * prior * sqrt(parent visits) / (1 + edge visits)` で選択します。未訪問手の Q は 0.5、同点では合法手生成順を維持します。value は現在の手番の勝率で、親への backup では `1-value` を使います。

訪問数は完了した simulation 数です。根の初回評価も一回として数えるため、根の訪問数と子 edge の合計は同じではありません。NN 評価数は別に返します。最善手は確定勝ちを優先し、確定負けを避け、それ以外は訪問数と prior の順で選びます。訪問数 0 では最初の合法手を返します。root が内部で引き分けや履歴上の勝ちとなっても、合法手があれば fallback を返します。トライルールでは勝ちとなる玉の移動手を返します。

`History` は開始局面以後の全手順で四回同一局面と連続王手を判定します。`twofold_repetition` は探索の根を含む直近16手に範囲を限り、直近の一致から現在までの王手を調べます。`Config::hand_repetition` による持駒の優劣判定は、根以外の節点で、根より前の対局履歴も含む直近16手を調べます。既定では無効です。葉の値だけに使うか、確定勝敗として親に伝えるかを選べます。

`draw_value_mode` は引き分けの価値を固定 0.5（`Fixed`）、直前の着手者別（`Mover`）、根の手番別（`Root`）から選びます。`Mover` では引き分けを親へ確定結果として伝えず、引き分けにした着手者の設定値を起点に、一手ごとに補数を取って戻します。根そのものが千日手のときは根の手番の設定値を報告します。

arena が上限へ達した場合は、完了した探索結果を返します。最大深さでは既に得た静的 value を使い、総手数の上限では引き分けとします。実行中の backend の forward は強制中断できないため、停止応答は一回の推論時間にも依存します。

設定 `leaf_dfpn_nodes_limit`（既定 0、無効）は、未展開の葉 1 個に使う df-pn のノード数を指定します。葉で不詰を証明した場合とノード数上限に達した場合も通常の推論を続け、部分木には判定の種類と、上限に達したときの予算を引き継ぎます。葉の df-pn はバッチの収集中に直列で走るため、ノード上限を大きくすると収集にかかる時間が伸びます。

根・葉とも、受け方に複数の合法応手がある詰みを df-pn の証明に基づいて採用します。`mate_line_valid_for_game` は返された PV 上で、合法な王手と詰み上がり、千日手（連続王手を含む）、探索内の同一局面 2 回（有効時）、手数上限、入玉宣言、探索内の持駒の優劣（有効時）を確認します。df-pn は自身の探索経路で循環を除外します。根の置換表は証明駒・反証駒による持駒違いの局面間の流用も行います。対局履歴や MCTS の終局設定は df-pn に渡らないため、PV 外の応手が対局ルールによって逃れになる可能性があります。

設定 `leaf_mate_plies`（既定 0、無効）は、根以外の未展開の葉で、推論前に調べる詰みの手数上限です。1・3・5 を指定できます。攻め方の王手と受け方の全合法応手をたどり、詰みを証明した枝すべてで対局ルールを確認します。攻め方が王手されていれば、王手を外す合法な逆王手を調べます。王手されていない残り 1 手の局面では近接王手に基づく `mate_1ply` を使うため、離れた位置からの王手など、一部の詰みを見逃すことがあります。反証キャッシュは使いません。葉の df-pn も有効な場合は、短手数判定で詰みが見つからなかった葉に df-pn を使います。

平手の中盤 3 局面で短手数判定の時間を測るには `cargo run --release -p rshogi-mcts --example short_mate_bench` を実行します。`-- --stdin` を追加すると、標準入力から 1 行 1 局面の SFEN を読みます。

## 同期 leaf batch

`Config { batch_size: 16, ..Config::default() }` で葉をまとめる上限を指定できます (1〜1024)。
既定の1、または evaluator が入力形式と `encoded_batch_capacity` の両方を宣言していない場合は、
従来の scalar loop を使います。backend の最大容量が小さければ、その容量までに制限します。
Rust の `Config` を全 field 指定で構築する場合は `batch_size: 1` を加えてください。

batch では一つの局面と履歴を葉ごとに undo / truncate して再利用します。未完了の葉を予約し、
完了訪問数と別の整数 inflight を持ちます。PUCT の Q は完了分の平均だけを使い、探索項の
`sqrt(parent visits + parent inflight)` と `1 + edge visits + edge inflight` で予約を考慮します。
同じ未展開 node を二度予約せず、予約で全枝が塞がった場合は部分 batch を直ちに処理します。
根の初回評価は単独で行います。既定の設定では、終局・確定済み・深さ上限の葉を見つけたときも部分 batch を処理します。

将来追加する合法手 edge の容量も予約し、既定では全出力の検査が済んでから選択順に展開・backup します。
`immediate_known_leaves` が有効なら終局・確定済み・深さ上限の葉を、`immediate_cache_hits` が有効なら
NN キャッシュに命中した葉を、その場で反映して次の葉を選びます。即時反映で根の結果が確定すると、残りの予約を解放して探索を終えます。
上限は完了分と予約分の合計で守り、結果の visits には完了分だけを報告します。
停止・時間上限は葉の収集中と forward の直前に確認します。未開始分は予約を解放して破棄し、
開始済み forward は完了後に全出力を検査して反映します。forward 自体は強制中断しません。

`batch_workspace_bytes()` は tree arena と別に確保した入力・出力・path・合法手・予約 metadata の
実 capacity を含む bytes を返します。node / edge の最大容量に応じた inflight 配列も含み、
allocator の管理領域は含みません。最初の batch run で確保して再利用し、入力形式や最大 batch が
変われば作り直します。evaluator 自身の batch/cache buffer は別です。

batch の選択順は scalar と異なり得ます。throughput の改善と探索品質・棋力は別に比較してください。

既定で無効の `lazy-batch-metadata` feature を有効にすると、inflight 配列と node の blocked フラグを
使用中の node と予約済みの将来 edge に応じて段階的に確保します。確保済みの容量は各 run で
再利用され、`batch_workspace_bytes()` は容量が増えたときに更新されます。tree arena の上限は
変わりません。この feature では探索エラー後に batch workspace を破棄するため、次の batch run
で再作成します。停止・時間上限・arena 上限で正常終了した場合は保持します。
