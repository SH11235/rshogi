# rshogi-dl-usi

policy/value モデルを使う、単一探索 worker の USI エンジンです。basic形式または `stm-tokens-v1` 形式の ONNX モデルと、ONNX Runtime API 24 対応の共有ライブラリが必要です。モデルは同梱していません。

```bash
cargo build --release -p rshogi-dl-usi --features onnx
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/rshogi-dl-usi
```

policy 出力の有限性検査を短絡しない走査へ切り替える比較用 feature は
`--features onnx,policy-validation-reduction` です。既定は無効で、NaN・無限大の拒否条件は変わりません。

CUDA 推論結果を pinned host memory で受け取るには `--features onnx,cuda-pinned-output` を指定します。既定は無効です。

基本 plane 入力の CUDA 推論で1局面専用セッションを使うには `--features onnx,cuda-basic-single-row-session` を指定します。`NNBatchSize` を2以上に設定すると、初期化時にモデルをもう一度読み込みます。起動時間とメモリ使用量に影響します。

Windows では共有ライブラリを `onnxruntime.dll`、実行ファイルを `.exe` に読み替えてください。必要な CUDA / cuDNN 等の依存ライブラリも runtime の仕様に合わせて配置します。

起動後の設定例です。

```text
usi
setoption name ModelFile value /path/to/model.onnx
setoption name Device value 0
isready
position startpos moves 7g7f
go nodes 128
```

`ModelFile` は input1 が 62 チャンネル、input2 が 57 チャンネル、policy が 2187 logits、value が sigmoid 適用済みの手番側期待スコアを持つモデルを指定します。対応外の shape や非有限の出力はエラーになります。

| Option | 既定 | 意味 |
|---|---|---|
| ModelFile | model.onnx | ONNX モデル |
| Device | 0 | CUDA device id。-1 は CPU。`GpuProvider=DirectML` では DXGI のアダプター番号 |
| CudaTF32 | true | false で CUDA TF32 を無効化。true は runtime の既定設定を維持。CPU では無効 |
| TensorRT | false | モデルを NVIDIA TensorRT の FP16 で実行（token 入力と基本形式の入力の両方） |
| TensorRTGraph | false | 基本形式（float / u8）と token 形式で、満杯のバッチを CUDA Graph で実行。Linux・Windows の CUDA 12 用 |
| TensorRTCacheDir | 空 | TensorRT エンジンのキャッシュ先ディレクトリ |
| NNCacheMiB | 0 | raw policy/value キャッシュの上限 MiB。0 は無効、最大1024 |
| NNBatchSize | 1 | 1 回の推論にまとめる葉の上限。`DiscardPendingLeafCollisions=true` では収集する試行数の上限。1〜256。1 は scalar 探索 |
| InferenceSlots | 1 | 推論スロット数。1〜8。2 以上で葉の収集と複数のバッチ推論を並行実行 |
| TreeMemoryMB | 4096 | 探索木の上限 MiB（1〜65536）。満杯になると探索を止める。batch の作業領域は別枠 |
| CpuctMilli | 1500 | PUCT の係数の千倍 |
| PolicyTemperatureMilli | 1000 | 合法手 softmax temperature の千倍 |
| MaxGamePly | 512 | 開始局面の手数を含む引き分けの上限。1〜100000 手 |
| MoveOverhead | 50 | 時計から差し引く余裕 ms |
| EnteringKingRule | CSARule27 | 既存 core の入玉宣言ルール |
| FpuMode | Fixed | 未訪問手の価値。Fixed（0.5）、Cumulative（選択ごとの累積）、Visited（訪問済みの辺の和） |
| OutgoingVisitStats | false | 節点自身の評価を親統計から除き、FPU・Q の平均と PUCT の訪問数に仮訪問を含める |
| FpuReductionMilli | 270 | 内部節点の FPU 引き下げ係数の千倍 |
| RootFpuReductionMilli | 0 | 根の FPU 引き下げ係数の千倍 |
| CpuctLogFactorMilli | 0 | 対数項の係数の千倍。0 で無効 |
| CpuctLogBase | 28288 | 対数項の基準訪問数 |
| CpuctLogAddOne | false | 対数項の訪問数に 1 を加える |
| RootHasOwnCpuct | false | 根で専用の初期係数と対数項を使う |
| RootCpuctMilli | 1500 | 根専用の初期係数の千倍 |
| RootCpuctLogFactorMilli | 0 | 根専用の対数係数の千倍 |
| RootCpuctLogBase | 28288 | 根専用の基準訪問数 |
| RootCpuctLogAddOne | false | 根専用の対数項の訪問数に 1 を加える |
| CpuctStdevScaleMilli | 0 | 標準偏差で探索係数を補正する割合の千倍。0 で無効 |
| CpuctStdevPriorMilli | 200 | 勝率尺度での標準偏差の事前値の千倍 |
| CpuctStdevPriorWeightMilli | 2000 | 分散の事前値の重みの千倍 |
| Threads | 1 | 同じ木を探索するワーカー数。1〜8。別名は `UCT_Threads` |
| WorkerBatches | 2 | 共有木で各ワーカーが保持する batch 数。1〜2。`Threads=1` の直列探索には影響しない |
| Eval_Coef | 600 | 表示する勝率の対数オッズに掛ける係数。1〜10000 |
| ScoreFromBestMove | false | true で最善手の勝率を根の手番視点で表示。最善手が未訪問の場合と false の場合は根の勝率を使用 |
| PV_Interval | 0 | 探索中の読み筋の最短出力間隔（ms）。0 は終了時のみ。正値は simulation または推論バッチの完了時に間隔を判定 |
| MultiPV | 1 | 1〜600。2 以上では途中経過・終了時に上位候補の読み筋を表示。勝ち確定を優先し、負け確定を後に置き、同順位なら訪問数、事前確率の順。各行の nodes は候補ごとの完了訪問数。nps は探索全体の速度。各行の score はその候補の勝率から換算し、1 行目は ScoreFromBestMove の設定にかかわらず最善手の値。未訪問なら score を省く。根で宣言勝ちが可能な場合は通常の読み筋を 1 行だけ表示 |
| DebugMessage | false | true で探索終了時に根の全候補の訪問数、事前確率、根の手番から見た勝率 q を表示。未訪問手は q none。手番開始の区間は `turn_start` に表示 |
| Resign_Threshold | 0 | 投了の閾値（千分率、0〜1000）。最善手の勝率が閾値を下回ると投了。0 で無効。未訪問なら勝率による投了は行わない |
| UCT_NodeLimit | 0 | 1 回の探索の訪問数上限（最大 1000000000）。0 で無効。go の訪問数上限と小さい方を使う。hashfull は節点と辺の使用率の大きい方を千分率で表示 |
| LoadModelOptions | false | true でモデルの隣にある設定ファイルを初期化時と isready 時に読み込む |
| DrawValueMode | Fixed | 引き分けの価値。Fixed は常に 0.5、Mover は直前の着手者、Root は根の手番で設定値を選ぶ。Mover では引き分けを親へ確定結果として伝えない |
| Draw_Value_Black / Draw_Value_White | 各 500 | Mover 用の先手／後手の価値（0〜1000）。着手者に設定値を与え、相手には補数を返す。根自体の引き分けは根の手番の値で報告する |
| DrawValueBlack / DrawValueWhite | 各 500 | Root 用の先手／後手の価値（0〜1000）。根の手番に設定値、相手番にその補数を使う |
| HandRepetitionMode | Disabled | 根以外の節点で、根より前の対局履歴も含む直近16手の同一盤面の持駒を比較する。LeafValue は優等を勝ち、劣等を負けとして葉を評価し、Proven はその勝敗を親にも確定結果として伝える |
| TwofoldRepetition | false | 根を含む探索中の直近16手で同一局面が再出現したら引き分け、連続王手なら王手側の負けとする。根に来る前の履歴には通常の四回判定を使う |
| HistoryWindowRepetition | false | 新しい非根の葉の反復判定を、4〜16手前の同一局面や持駒の優劣を調べる方式に切り替える。通常の四回同一局面判定・TwofoldRepetition・HandRepetitionMode は使わない |
| GenerateAllLegalMoves | true | false では歩・角・飛の成れる手の不成と、敵陣2段目に進む香の不成を省く。`position` の手順では全合法手を受理する |
| Random_Ply | 0 | 抽選する最終手数。0 で無効。根の確定結果と勝ち確定の手を優先する。抽選では負け確定の手を除き、訪問数・事前確率の順に並べ、最初の未訪問手または許容差を超える手の直前までを、訪問数の逆温度乗に比例して抽選。OS 由来の乱数を使い、seed 指定での再現はできない |
| Random_Temperature | 10000 | 訪問数の重みに使う温度（千分率） |
| Random_Temperature_Drop | 1000 | 2 手ごとの温度の減少量（千分率、温度の下限は 0.1） |
| Random_Cutoff | 15 | 先頭の手から許容する勝率差（千分率） |
| Random_Cutoff_Drop | 0 | 2 手ごとの許容差の減少量（千分率、許容差の下限は 0） |
| PropagateOutcomeBounds | false | 子の勝敗の上下限を反転して親へ伝え、上下限が一致した局面を確定する。Mover では内部の引き分けを確定しない |
| CorrectProvenValues | false | 結果が確定した節点と祖先で、過去の訪問の価値を確定値に補正する |
| PreferMateDistance | false | 勝ち確定手は短い順、負け確定手は長い順で優先する |
| BestMoveMode | Visits | 確定勝ち、引き分け・未確定、確定負けの順に優先する。Visits は結果と有効な詰み距離の条件が同じなら最多訪問手。VisitGatedQ は根の結果が未確定で基準手が中間順位の訪問済みの手なら、同順位で必要訪問数を超える候補を Q で比較する。VisitLeadEarlyStop と併用不可。時間延長と訪問分布による早期終了は併用でき、これらの時間判定では訪問数の首位を基準にする。序盤の抽選が有効な手数では抽選を優先 |
| BestQExponent | 40 | `VisitGatedQ` で通常時に使う必要訪問割合の指数 |
| BestQFloorMilli | 180 | `VisitGatedQ` で通常時に使う必要訪問割合の下限（千分率） |
| BestQStrictExponent | 25 | `VisitGatedQ` で少数訪問時に使う必要訪問割合の指数 |
| BestQStrictFloorMilli | 325 | `VisitGatedQ` で少数訪問時に使う必要訪問割合の下限（千分率） |
| BestQStrictBelowVisits | 100 | `VisitGatedQ` で根の訪問数がこの値未満なら少数訪問用の条件を使う |
| VirtualLoss | false | true では batch の評価待ちの訪問を一時的に勝率 0 として辺の平均に含め、探索中の手を選ぶ |
| DiscardPendingLeafCollisions | false | 推論待ちの葉に衝突した試行を破棄し、仮訪問を batch 終了まで保持する。`NNBatchSize` を試行数の上限にする |
| GpuProvider | CUDA | `Device` が 0 以上のときの実行プロバイダー。CUDA または DirectML（Windows のみ） |
| TensorRTCachePerConfiguration | false | true で、キャッシュをモデルの内容・GPU 名・`NNBatchSize`・入力形式・精度・ONNX Runtime の build ごとの下位ディレクトリに分ける。`TensorRTCacheDir` の指定と CUDA 12 の runtime が必要 |
| TensorRTTimingCache | false | true で、TensorRT の builder が計測した層ごとの実行時間を `TensorRTCacheDir` の直下に保存し、別のモデルや `NNBatchSize` のエンジン作成で使い回す。`TensorRTCacheDir` の指定が必要 |
| TensorRTContextMemorySharing | false | true で、TensorRT の実行コンテキストどうしで作業用の device メモリを共有する |
| TensorRTLayerNormFP32 | false | true で、TensorRT の FP16 エンジンで LayerNorm 内の Pow と Reduce を FP32 で実行する。エンジンは名前に `layer-norm-fp32` を含む下位ディレクトリに作り直す |
| TensorRTBatchProfiles | `<empty>` | 基本形式の TensorRT モデルで使う追加バッチ上限。例は `16,32,48,64`。1 以上 `NNBatchSize` 未満の整数を重複なしの昇順で指定し、`NNBatchSize` は自動で末尾に入る。空欄は単一プロファイル。token 形式と `TensorRTGraph` との併用はエラー |
| InferenceThreads | 1 | ONNX Runtime が 1 つの演算の中で使うスレッド数。1〜256。`Device=-1` の CPU 推論を複数コアで実行する |
| NNCacheStorage | FullPolicy | キャッシュ 1 件に保存する policy。FullPolicy は 2187 個すべて、LegalMoves は合法手の分だけ |
| NNMinBatchSize | 1 | 最小実行幅（1〜NNBatchSize）。不足行は同じ局面を複製し、実局面の出力だけを使う |
| TensorRTPadToGraph | false | TensorRTGraph 有効時に端数のバッチも NNBatchSize 行まで埋めて CUDA Graph で実行。追加行の出力は捨てる |
| MoveHorizonTime | false | 手数と MaxGamePly から最小・最適・最大時間を計算。false は残り時間の 1/30 に加算と秒読みを足す固定式 |
| NetworkDelay | 400 | 手数を使う配分式の通信余裕（ms） |
| NetworkDelay2 | 1400 | 同じ式で持ち時間から差し引く切れ負け対策の余裕（ms） |
| MinimumThinkingTime | 2000 | 同じ式の最小思考時間（ms）。残り時計が優先 |
| SlowMover | 100 | 同じ式の最適時間の倍率（%） |
| RoundUpToFullSecond | true | 同じ式で思考時間を秒境界に切り上げる |
| VisitLeadEarlyStop | false | 通常予算の 1/10 と最小時間の経過後、残り訪問の見積もりより首位の差が大きいと終了。合法手が一つなら最小時間で終了 |
| ExtendCloseSearch | false | 21 手目以降、残り持ち時間が判定時の通常予算の 2 倍を超え、上位 2 手の訪問が僅差か次点の勝率が上なら、一度だけ最大 2 倍に延長 |
| VisitDistributionInterval | 100 | 根の完了訪問を何回積むごとに分布を比較するか |
| MinVisitKLGainMicros | 0 | 前回からの訪問分布の KL 増分が 1 訪問当たり設定値の百万分の一を下回れば最小時間以降に停止。0 で無効 |
| PolicyKLTime | false | 訪問分布から方策への KL の 4 倍（0.5〜4 倍）を実績補正前の通常予算に掛ける。UseTimeHistory 併用時も KL 補正による増加は元の予算の 4 倍まで。最小・最大時間と絶対期限を守り、僅差延長の成立後は再補正しない |
| CompareConvergingLines | false | VisitLeadEarlyStop の判定で、通常予算の 1/8 以降に首位と次点の読み筋が 2 手先か 4 手先で合流したら三番手と比較 |
| UseTimeHistory | false | 同一対局での実時間 ÷ 通常予算の平均で次の通常予算を割る。補正は 0.5〜2 倍で、最小・最大時間の範囲内。対局開始・終了、手順の巻き戻し・分岐で初期化。GUI が毎手 `position sfen <現局面>` だけを送ると履歴は毎手初期化され、補正は働かない |
| CountBatchDuplicateMisses | false | キャッシュ有効かつ batch 幅が 2 以上のとき、同じ batch 内の先行 miss と入力が一致した行数を探索ごとに合計し、`info string nn_batch_duplicate_misses` で表示する。推論には重複行も渡す |
| ImmediateCacheHits | false | batch 収集中、NN キャッシュに命中した葉を即座に展開し、その訪問を次の選択に反映する。命中した分の推論行は補充しない |
| ImmediateKnownLeaves | false | batch 収集中、終局・確定済み・深さ上限の葉を即座に反映し、収集を続ける。即時反映は 1 batch の幅まで |
| BatchTreePercent | 0 | 各 batch の収集開始時に、木のノード数の指定割合（1〜100%、端数切り捨て、最低 1 行）まで収集する。0 は無効。いずれも `NNBatchSize` と評価器の容量が上限 |
| ReuseSubtree | false | 手数を含む開始 SFEN が同じで着手列が続いていれば、実際に指された枝の訪問統計と読み筋を引き継ぐ |
| ReuseSubtreeMaxNodes | 0 | 持ち越す部分木の節点数の上限。0 で件数制限を解除 |
| MovePathSubtreeReuse | false | `ReuseSubtree=true` のとき半容量を超える部分木や `DrawValueMode=Mover` でも再利用できる。共有木は原則として節点・辺をそれぞれ容量の半分まで詰める |
| USI_Ponder | false | `go ponder` と `ponderhit` を受理し、読み筋の応手を `bestmove` に付ける |
| Stochastic_Ponder | false | ponder 中は予想手を戻した相手番を探索する |
| LeafMatePlies | 0 | 根以外の未展開局面で、推論前に調べる短手数の詰みの上限（0・1・3・5）。0 で無効。詰みを確認した葉は勝ちを確定する。 |
| LeafDfpnNodesLimit | 0 | 根以外の未展開局面で、推論前に使う df-pn のノード数上限（0〜10000）。0 で無効。短手数判定も有効な場合は、そちらで詰みが見つからなかった葉を調べる。 |
| RootMateSearch | true | MCTS と並行して CPU の専用スレッドで根の df-pn を行う。対局履歴・手数上限に照らして確認できた詰みは初手を採用する。MultiPV でも証明した 1 本だけを `score mate` とともに表示し、投了閾値は適用しない。 |
| RootDfpnNodesLimit | 0 | 根の df-pn のノード数上限。0 でノード数上限なし。 |
| RootDfpnTimeMillis | 300 | 時計付きの探索で MCTS が先に終わった場合、df-pn の終了を `go` からこの時間（ms）まで待つ。手番の時間上限と絶対期限も適用する。0、明示的な `go nodes`、`stop` では追加で待たない。別名は `DfPn_Min_Search_Millisecs`。 |
| DfPn_Hash | 2048 | 根の df-pn に使う置換表のサイズ（1〜4096 MiB）。有効時に専用スレッドとともに確保し、手番をまたいで領域を再利用する。 |

根・葉の df-pn は、受け方の全合法応手をたどり、対局履歴と終局設定の下ですべての枝が詰むことを確認してから採用します。枝を復元できない場合や、検証予算を使い切った場合は MCTS の探索を使います。根で詰みを採用した場合、検証した最長の枝を表示します。`LeafMatePlies` も詰みを証明した枝すべてで対局ルールを確認します。判定の詳細と計測方法は [rshogi-mcts の README](../rshogi-mcts/README.md) を参照してください。

根の df-pn は `go ponder` でも `position` が示す局面を調べ、`ponderhit` 後も同じ探索を続けます。確率 ponder 中は証明が見つかっても MCTS を続け、的中した `ponderhit` で証明を使います。予想が外れた場合は証明を破棄します。証明はその手番だけに使い、投入済みの推論は回収してから着手を返します。以前の `RootDfpnTimeMillis=0` はオプションによる時間上限を解除する設定でした。時計付き探索では、通常予算と絶対期限の短い方の半分から経過時間を引いた上限が適用されていました。現在は MCTS 終了後に追加で待つ時間が 0 になり、MCTS 中は df-pn が並行して走ります。

`ReuseSubtree=true` では、GUI は開始局面とそこからの全着手を `position` で送ります。`go nodes N` と `UCT_NodeLimit` は今回新たに完了する訪問の上限です。`info nodes`・NPS も今回の訪問から求め、候補手の比較には継承分を含めます。`DebugMessage=true` で継承訪問数と探索器ごとの破棄理由別累計を表示します。

どちらの再利用方式でも、手数を含む開始 SFEN が一致し、前回までの着手列が新しい着手列の先頭と一致する必要があります。追加の着手をたどって部分木を選びます。手順の分岐・巻き戻し、未探索の枝、`isready`・`setoption`・`usinewgame`・`gameover` の後は新しい木で探索します。`DrawValueMode=Root` の場合と、通常の反復判定で `TwofoldRepetition=true` または `HandRepetitionMode` が有効な場合も新しい木で探索します。既定の再利用方式では、さらに `DrawValueMode=Mover` の場合や、部分木に通常の千日手・連続王手による確定がある場合も再利用しません。既定の再利用方式では、部分木の節点数か辺数がそれぞれの容量の半分を超えた場合は新しい木で探索します。木の領域はその場で詰め、作業用の添字配列を持ち越す節点数に応じて別途確保します。

`MovePathSubtreeReuse=true` では、全容量までの部分木が再利用候補になり、`DrawValueMode=Mover` や部分木に通常の反復による確定結果がある場合も再利用できます。どちらの方式でも `ReuseSubtreeMaxNodes` の正の上限を超える部分木は破棄します。既定の 0 では節点数の追加制限を設けません。

`Threads>1` かつ `ReuseSubtree=true` で、通常探索（`go ponder` と `go infinite` を除く）が着手（`resign`・`win` を除く）を返した場合に、`bestmove` の送信後に共有木を詰め直します。`MovePathSubtreeReuse=true` では、根と直下の子、終局結果や証明が付いた節点、確定印のある辺の子と、そこに至る経路を保持します。残りは浅い節点から残し、節点と辺それぞれの容量の半分を次の探索用に空けます。必須の枝が半分の容量に収まらない場合は、着手に沿って切り出した部分木をすべて残します。子を刈った辺にも訪問数と評価値の合計は残り、次に選ばれたときに子を作り直します。探索開始時に根を付け替えて詰め直す場合も、同じ条件で刈ります。

`MovePathSubtreeReuse=true` で次の `position`・`go` を受信した場合、開始前なら詰め直しを省きます。詰め直しが始まっていれば、書き換え前なら旧木を引き継ぎ、書き換え中なら共有木の区画を解放します。既定の `MovePathSubtreeReuse=false` では、これらの入力を受信しても詰め直しを続けます。

探索は arena の全容量まで使えます。容量不足で止まった場合は完了分を返し、`Threads=1` ではその木を破棄します。直列探索での詰め直しは次の探索準備で行い、通常予算の半分、最小思考時間、`stop` または `ponderhit` の期限のいずれかで打ち切った場合は、残り時間で新しい木を探索します。

`HistoryWindowRepetition=true` では対局履歴も含めて4、6、…、16手前を近い順に調べ、同一局面または持駒に優劣のつく同一盤面を見つけた時点で結果を確定します。同一局面の最初の再出現は引き分け、連続王手側は負け、同じ盤面で持駒が優等なら勝ち、劣等なら負けです。新しい非根の葉では手数上限を先に判定します。窓内に該当がない場合は宣言勝ちや合法手なしなどの局面の判定に進みます。反復判定は履歴窓で完結し、通常の四回同一局面判定や `TwofoldRepetition`・`HandRepetitionMode` の判定には進みません。短手数の詰み判定と根・葉の df-pn の証明検証にも、MCTS と同じ終局判定を使います。この反復設定とその確定結果は部分木の再利用を妨げません。反復で閉じた葉が実際に指された場合、その局面を根として展開します。

根用の cpuct・FPU 係数は新しい根で選択するたびに適用します。節点に蓄えた価値・平方偏差・選択した事前確率の和は係数を含まないので引き継ぎます。訪問分布の KL は新しい根の着手別訪問数を初回の基準にします。時間予算は毎回計算し、対局中の時間使用実績は `UseTimeHistory` の規則に従います。

`setoption` で受理する別名は次のとおりです。

| 別名 | 既定 | 意味 |
|---|---|---|
| DNN_Model | model.onnx | ModelFile の別名。相対パスはプロセスの作業ディレクトリが基準 |
| DNN_Batch_Size | 1 | NNBatchSize の別名。1〜256 |
| Softmax_Temperature | 100 | 方策温度の百分率。1〜10000。174 は PolicyTemperatureMilli の 1740 と同じ |
| Draw_Ply・MaxMovesToDraw | 512 | MaxGamePly の別名。1〜100000 手。別名に限り 0 も受理し、100000 手に置き換える |

モデルが `model.onnx` の場合、添付ファイル名は `model.onnx.ini` です。UTF-8（BOM 可）で 1 行に 1 件、たとえば `Softmax_Temperature=174` と書きます。空行と `#` で始まる行は読み飛ばします。`setoption` で明示した設定（別名を含む）が優先されます。適用した値は `info string 名前=値` で確認できます。不明な名前、明示指定と重なる行を含む値の誤り、添付ファイル内のモデルパスや読み込みスイッチの指定はエラーになり、そのファイルの設定は適用されません。ファイルがない場合や読み込みを無効にした場合は、明示指定とエンジンの既定値を使います。

GUI が保存済みの設定を再送するとき、後続の別名の既定値で上書きしないよう、`usi` では代表名だけを宣言します。`setoption` は表中の別名 `DNN_Model`、`DNN_Batch_Size`、`Softmax_Temperature`、`Draw_Ply`、`MaxMovesToDraw` も受理します。別名と元の名前は、最後に正常に受理した値を共有します。`DNN_Model` にはモデルのあるディレクトリを含めたパスを指定できます。

`BestMoveMode=VisitGatedQ` では確定勝ちを最優先し、確定引き分けと未確定を同じ中間順位に置き、確定負けを最後にします。根の結果が未確定で、中間順位の訪問済みの手が基準手になった場合に、同順位の候補を比較します。基準手は中間順位の最多訪問手で、訪問数が同じなら Q が高い手を選びます。Q は根の手番側から見た訪問値の平均（勝ち 1、負け 0）で、確定引き分けには設定に応じた引き分け値を使います。

必要訪問割合は、基準手との Q の差を 2 倍して 0〜1 に収めた値を d として、`max((1 − d)^指数, 下限)` です。候補の訪問数が最多訪問数とこの割合の積を厳密に超えた場合に限り、Q の高い手に切り替えます。根が 100 訪問未満なら既定で指数 25・下限 0.325、100 訪問以上なら指数 40・下限 0.18 を使います。

候補の勝率は根の手番から見て勝ち確定なら 1.0、負け確定なら 0.0、それ以外は完了訪問の平均です。`score cp` の換算では勝率を 0.001〜0.999 に収めます。

早期終了と延長は持ち時間が残っている時計探索で有効です。訪問数指定・固定時間・無制限・秒読みのみの場合は適用しません。訪問数指定に時計を併記した場合も固定式を使います。固定式の最小時間は 0 で、持ち時間と秒読みを併用すると秒読みより前に打ち切る場合があります。

絶対期限は探索開始から測り、残り持ち時間＋秒読みから `MoveOverhead` だけを引きます。`NetworkDelay` は手数を使う配分式の中で差し引きます。延長後も配分式の最大時間と絶対期限が上限です。

`Cumulative` は親の平均勝率から「係数 × 累積した事前確率の平方根」を引き、下限を 0 にします。親の平均勝率の分母は、通常は完了訪問数、`OutgoingVisitStats=true` では完了訪問数と仮訪問数の合計です。

累積事前確率には同じ手の再選択も数えます。batch の収集中、予約で降りられない子から 1 段戻って親で選び直したときも、選んだ手の事前確率を加算します。予約を取り消した後も累積値は保持します。確定勝ちを即座に選ぶ場合と候補がない場合は加算しません。

`Visited` は完了訪問がある辺の事前確率を各辺 1 回だけ数え、引き下げ後の値をそのまま使います。`FpuReductionMilli` と `RootFpuReductionMilli` は勝率尺度の千分率で指定します。

探索係数は `初期値 + factor × ln(1 + (N + offset) / base)` です。N は予約を含む親の訪問数、offset は AddOne が有効なら 1 です。`RootHasOwnCpuct` が無効なら根も内部と同じ設定を使います。

標準偏差による補正は、探索項に `1 + scale × (標準偏差 / 事前値 − 1)` を掛けます。完了訪問が 1 回以下では倍率は 1 です。標準偏差は勝率 0.5 を原点とし、各訪問の重みを 1 とした値から求めます。`TreeMemoryMB` の arena に加え、節点の上限件数あたり累積 FPU は 4 バイト、標準偏差補正は 8 バイトを有効時に確保します。

`go nodes`、`go movetime`、`go btime/wtime` と `binc/winc`、`byoyomi`、`go infinite`、`stop` に対応します。思考時間は `go` の受信時刻から数え、直前の探索の回収、モデルの初期化、探索開始時の木の詰め直しも含みます。nodes は完了した MCTS simulation の数です。`RootMateSearch=true` で詰みがある局面では、df-pn と MCTS の終了順によって `go nodes N` の訪問数や着手が変わることがあります。depth は読み筋の長さ、hashfull は arena の使用割合で、NNUE の αβ探索とは意味が異なります。評価要求数は `info string evaluations`、実際の backend 呼び出し数は `nn_calls`、ヒット数は `cache_hits`、cache の確保量は `cache_bytes` に出力します。

`NNBatchSize > 1` では、単一 worker が複数の未評価の葉を予約し、batch 推論します（`InferenceSlots=1` では同期推論、2 以上は後述）。
`ImmediateCacheHits`・`ImmediateKnownLeaves`・`BatchTreePercent` は `NNBatchSize` が 2 以上のときだけ効きます。
`ImmediateCacheHits` にはさらに `NNCacheMiB > 0` が必要です。キャッシュ命中はその回の収集幅に数え、
既知の葉は同じ幅まで別に即時反映できます。両方を有効にすると、1 回の収集で即時反映する葉は最大で収集幅の 2 倍です。
最初の root 評価は1局面で、訪問数・時間・stop・同時に選べる葉の数によって小さい batch も発生します。
`NNBatchSize` は最大値で、毎回その局面数を推論する指定ではありません。訪問予約は完了訪問数と
区別し、`go nodes` と報告する nodes は完了した simulation 数を使います。
batch 探索は評価前の訪問予約によって葉の選択順が変わるため、同じ nodes の scalar 探索との
bestmove・PV・value の一致や、速度・棋力の改善を保証しません。既定1は scalar 経路を維持します。

`OutgoingVisitStats=true` では節点の訪問数と勝率和に、その節点から着手した結果だけを集計します。葉の初回評価は着手元の辺に返します。根の初回評価も `go nodes` に数えず、`info nodes` は根の辺を通った新規の完了訪問数を示します。`FpuMode=Cumulative` と組み合わせると、FPU は着手の結果の和を完了訪問と仮訪問の合計で割り、累積事前確率に応じて引き下げます。この組み合わせで結果の和が 0 のとき、FPU は 0 です。

`DiscardPendingLeafCollisions=true` では、推論待ちの葉も選択対象にし、衝突した試行を経路ごと破棄します。その経路の仮訪問は batch の推論が終わるまで Q の分母と探索項に含めます。キャッシュ命中と既知の葉はその場で反映し、それぞれ衝突と同様に 1 試行を消費します。`NNBatchSize=128` なら最大128試行です。指定の完了訪問数を超えないよう、有効な予約数も数えます。`Threads=1` では、`InferenceSlots` が 2 以上でも木の担当は 1 本で、推論は投入順に反映します。

batch の収集中に根の結果が確定すると、未投入の推論行を取り消します。また、`DrawValueMode=Fixed` では内部の引き分けも確定するため、`go nodes` の上限より早く終了することがあります。

batch 有効時だけ、別の `info string` 行に `nn_positions`（backend へ渡した局面数）、
`nn_batch_limit`（設定上限）、`nn_batch_mean`（nn_positions / nn_calls。呼出し0回なら0）、
`mcts_batch_workspace_bytes`（予約・入力・出力 buffer）、`cache_batch_workspace_bytes`
（cache wrapper の batch 用 buffer）を出力します。cache hit 数は局面数です。
既存の `info string nn_calls ... cache_hits ... cache_bytes ...` 行の形式は変わりません。

`NNCacheStorage=LegalMoves` は、完全入力の照合はそのままに、1 件を合法手の label と温度を掛ける前の logit と value に
縮めます。同じ `NNCacheMiB` で保持できる件数が増えます。探索が読む値は FullPolicy と同じですが、
置換の方式（書き込み順の環状領域）が異なるため、hit 数は FullPolicy と一致しません。

`GpuProvider=DirectML` は、DirectML を含む Windows 版の ONNX Runtime（`onnxruntime.dll` と `DirectML.dll`）を
`ORT_DYLIB_PATH` に指定して使います。NVIDIA 以外の GPU でも動きます。TensorRT・`CudaTF32`・CUDA 向けの
build feature は効きません。DirectML が対応しない演算は ONNX Runtime が CPU で実行します。

`TensorRTCachePerConfiguration=true` の下位ディレクトリの名前は、`.onnx` ファイルの内容のハッシュ、CUDA Runtime が
報告する GPU の製品名、`NNBatchSize`、入力形式、精度の設定、ONNX Runtime の build 情報のハッシュから作ります。
モデル・GPU・`NNBatchSize`・ONNX Runtime を替えても、古いエンジンを読み込みません。TensorRT・CUDA・ドライバーの版と、
`.onnx` の外に置いた重みファイルは名前に入らないので、それらを替えたときは `TensorRTCacheDir` を変えてください。

`TensorRTBatchProfiles` を指定すると、入力行数を収める最小の上限を選び、その上限に最適化したセッションで
実際の行数を推論します。各範囲（末尾の最大バッチまでの範囲を含む）について推論スロットごとに
個別の TensorRT セッションを作るため、モデルの読み込み時間と GPU メモリ使用量は範囲数 × `InferenceSlots` に応じて増えます。
キャッシュは `TensorRTCachePerConfiguration` の値にかかわらず、全上限の組み合わせと各範囲ごとに分かれます。

`compact_basic_onnx.py` で変換した u8 モデルを TensorRT で使う場合は、グラフ全体を TensorRT EP で
実行する想定です。先頭の Cast/Expand は TensorRT がサポートしています。グラフが分割され、
動的形状の中間テンソルが TensorRT EP の入力になると、セッションの構築に失敗することがあります。

`TensorRTTimingCache` は 2 つ目以降のエンジンの作成時間を縮めるためのものです。timing cache を使って作った
エンジンは、使わずに作ったエンジンと層の実装の選択が異なり得るので、出力の下位の桁が一致するとは限りません。
エンジンの保存先は timing cache、コンテキストのメモリ共有、LayerNorm の FP32 の組み合わせごとに分かれます。
timing cache のファイルは、信頼できる機械で作ったものだけを置いてください。

`USI_Ponder=true` で受理する `go ponder` は時計を保留し、`ponderhit` で通常の予算を開始します。`stop` は直ちに探索を止めて着手を返します。`USI_Ponder=true` では読み筋の2手目を `bestmove` の `ponder` に出します。`Stochastic_Ponder=true` では `position` の最後の手を戻した相手番を探索し、hit 時にその手を進めます。手順が空なら通常の ponder になります。どちらも既定は false です。ponder 中の `isready` は探索を続けたまま `readyok` を返します。相手番を探索している間は途中の読み筋を表示しません。hit 時は `ReuseSubtree=false` でも予想手の枝をその探索に引き継ぎます。予想が外れた後にも相手番の木を使うには `ReuseSubtree=true` にしてください。

定跡、`go depth`、`go mate`、`go searchmoves` には対応しません。対応外の go パラメータを黙って無視せずエラーにします。`go infinite` は木が満杯や終局でも stop まで bestmove を待ちます。通常の go はメモリ上限で早期に終わる場合があります。

GUI、既存の tournament、CSA client からは通常の外部 USI エンジンとして使用します。`ModelFile` 等を個別 USI option として指定してください。NNUE の EvalFile や edition の指定は不要です。局面の手順を保つには `position startpos moves ...` または開始 SFEN と moves を渡してください。

`isready` はモデルの読み込みと一回の warmup を完了してから readyok を返します。内部の引き分け評価を USI の終局通知として送りません。合法手がある root では fallback を返すため、対局の総手数上限や千日手の裁定は runner 側と揃えてください。

`NNBatchSize > 1` では scalar warmup に加え、指定した最大 batch を cache の重複除去を通さず
一度推論してから readyok を返します。全 input/output が動的 batch に対応するモデルが必要です。
固定 batch のモデル、最大 batch の推論失敗、確保失敗は明示的なエラーになります。
CPU への切替、精度の切替、batch size の縮小による再試行は行いません。
option 変更は実行中の探索を stop / join した後にモデル・cache・探索器を破棄し、次の isready / go
で再構築します。探索中の isready は実行中の session を作り直しません。

`Threads=2..8` ではワーカーが同じ木を選択・展開します。`WorkerBatches=2` では一方の batch を推論に出しながら、もう一方で葉を収集します。`WorkerBatches=1` では各ワーカーが空いた推論スロットへ直接 batch を送り、完了通知を受けて結果を木に反映してから次の葉を収集します。バッチの作業領域と葉の詰み探索器は次の探索でも使います。
推論待ちの葉の上限は `Threads × WorkerBatches × NNBatchSize` です。待ちが多いほど、未反映の評価が増え、同じ訪問数でも探索の質が落ちることがあります。
`NNBatchSize > 1` と `InferenceSlots=2..8` が必要で、`CorrectProvenValues=true` とは併用できません。
同じ訪問数でもスレッド間の処理順により着手や評価値が変わることがあります。
木の節点と辺は区画単位で必要時に確保し、詰め直し後も確保済みの区画を使い回します。部分木を再利用するときは根を付け替え、訪問統計と証明を引き継ぎます。
着手後は、実際に選んだ手の子を根とする部分木を再利用できる場合に詰め直します。探索開始時に根を付け替えた場合も、予算まで走った直近の通常探索の増加量から空きが足りないと見込めば詰め直します。`go infinite` の後は木と確保済みの区画を保持し、次の探索の開始時に区画を再利用して木を初期化します。
通常探索の `bestmove` を送信し、必要な詰め直しを済ませた後、直近 4 回の通常探索で増えた節点数・辺数それぞれの最大値の 1.5 倍まで、次の探索で使う区画を初期化します。`position` または `go` が届くと、確保済みの区画を残して初期化を区画の境界で打ち切ります。探索開始時の追加確保は節点・辺それぞれ最大 4 区画で、残りは探索中に必要に応じて補います。通常 ponder の `ponderhit` は同じ根から続行し、確率 ponder では応手に対応する節点へ根を付け替えます。
`quit`、`usinewgame`、`gameover`、`isready` が詰め直しや区画の初期化中に届くと、中断できる点で処理を止め、共有木の区画を解放します。探索中に `isready` が届くと、通常探索では探索を続けながら再利用の世代を進め、ponder では探索と世代を維持して `readyok` を返します。探索終了後の `isready` は共有木の区画を解放します。`hashfull` は未回収分も含む節点と辺の arena 使用率の大きい方です。
`DebugMessage=true` では、`tree_arena` に探索開始時の確保量と所要時間、探索中の区画補充待ちの回数と全ワーカーの合計待ち時間を出力します。`tree_arena_after_bestmove` には `bestmove` 後の区画の確保量と所要時間を出力します。
共有木の節点と辺にはロックや訪問予約などの情報が加わるため、同じ `TreeMemoryMB` で格納できる節点・辺の上限は `Threads=1` より小さくなります。
`InferenceSlots` は全ワーカーで共用する同時推論数の上限です。同時に実行できる数は `Threads × WorkerBatches` と `InferenceSlots` の小さい方です。
各スロットは専用の推論セッションを使います。`WorkerBatches=1` で `InferenceSlots >= Threads` にすると、全ワーカーが同時に推論を依頼できます。`Threads=4` と `InferenceSlots=2` の組み合わせも有効で、スロットが埋まっている間は空きを待ちます。
`InferenceThreads` は推論セッション内で使う CPU スレッド数です。

`InferenceSlots=1` は従来どおり探索スレッドで同期推論します。2 以上では、同じモデル・設定・デバイスを使う
推論セッションをスロットごとに作ります。`isready` で各セッションの作成と warmup を直列に済ませるため、
各セッションは同じ `TensorRTCacheDir` を使えます。スロット数に応じてセッションと入出力バッファのメモリが増えます。
`NNBatchSize=1` との併用は `isready` / `go` でエラーになります。`TensorRTGraph=true` にすると、スロットごとに CUDA Graph のセッションを作り、`isready` の warmup（満杯の batch を数回）で capture まで済ませます。これは ONNX Runtime の TensorRT EP が通常の実行 1 回の後に capture することを前提にしています（ONNX Runtime 1.24 で確認）。

`Threads=1` では木の更新と NN キャッシュの参照・登録を探索スレッドが行い、推論結果を投入順に反映します。そのため、
同じ初期状態・スロット数・固定訪問数であれば、ワーカーの完了順で探索結果は変わりません。
停止・期限などで探索を終える際は、投入済みの推論をすべて回収してから応答します。そのため `stop` から
`bestmove` までに、投入済みの推論の残りの実行時間がかかります。
`info string nn_calls` と `nn_positions` は全スロットの合計です。

`NNCacheMiB` は選択された形式の全入力を照合し、合法手フィルタや temperature を適用する前の出力を保持します。`ReuseSubtree` の設定にかかわらず、cache は同じ対局中に保持します。`usinewgame` / `gameover` と option 変更で破棄します。`isready` で指定容量を確保して初期化するため、その分の常駐メモリが必要です。上限は key・出力・metadata・特徴量 buffer に適用し、allocator の管理領域やモデル・ORT・探索木のメモリは含みません。固定訪問数の結果を保つための機構であり、時間制限では完了訪問数が変わり得ます。

`Threads=1` の `TreeMemoryMB` は node / edge arena の予算です。辺 1 本は 40 バイトで、中盤の局面なら
1 GiB で約 25〜30 万節点が入ります。これに加え、有効な機能に応じて累積 FPU・標準偏差・
勝敗の証明・葉の詰み記録の付帯配列が、節点の上限件数あたり最大約 24 B 必要です。
Windows の既定 allocator では、これらの容量を予約した時点でコミットチャージが発生します。
対局ツールなどで多数のエンジンを同時に動かす場合は、各エンジンの `TreeMemoryMB` を明示してください。

MCTS の batch workspace と cache の batch workspace はそれぞれ別枠で、`TreeMemoryMB`・
`NNCacheMiB` の予算に加わります。`mcts_batch_workspace_bytes` には全スロットの葉・経路・
入出力バッファと、arena の上限に応じて予約した共有の訪問予約 metadata が含まれます。
共有木探索では訪問予約を節点・辺に含め、batch workspace の表示は各ワーカーの 2 組のバッチと探索用作業領域の合計です。
`Threads=1` は同期 batch と複数スロットのどちらでも、予約 metadata を木に追加した節点・辺の分だけ順次初期化します。
複数スロットではキャッシュ専用の batch workspace を確保せず、各スロットのバッファを再利用します。
`NNCacheMiB=0` でも MCTS の batch workspace は必要です。既定の `NNBatchSize=1` では両方とも 0 B です。

`stm-tokens-v1` モデルは int64 の `tokens:[B,96]` を受け、同じ policy2187 / value1 を返します。81マスと14持駒を手番視点に正規化し、最後に元の先後を示す token を置きます。履歴は入力に含めず、千日手・連続王手などの裁定は探索側で行います。metadata に以下の3項目が必要です。未知形式・metadata 不整合・shape/dtype の不一致は読み込みエラーになります。

| metadata | 値 |
|---|---|
| rshogi.input_format | stm-tokens-v1 |
| rshogi.policy_format | direction-destination-2187-v1 |
| rshogi.value_format | stm-expected-score-sigmoid-v1 |

value は手番側の期待スコア（勝ち1、引き分け0.5、負け0）です。モデルの学習ルールと `EnteringKingRule` 等の設定を揃えて使ってください。token形式のモデル定義・export は [Python package](../../python/rshogi-dl/README.md) を参照してください。既存 tools の basic 専用 API では token モデルを受理しません。

`TensorRT=true` には GPU 対応の ONNX Runtime と、その TensorRT execution provider に対応する NVIDIA TensorRT ライブラリが必要です。token 入力と基本形式の入力（`input1`・`input2`）のどちらのモデルも使えます。モデルの入力形式は読み込み前にメタデータから判定します。`Device` に CUDA device id を設定してください。TensorRT が担当しない演算には ONNX Runtime の CUDA 等が使われます。TensorRT の FP16 と通常の CUDA では推論値に差が出る場合があります。

初回の `isready` では、1〜`NNBatchSize` の入力に対する TensorRT エンジンを構築します。複数プロセスで使う場合は、モデル、設定、GPU を揃えた1プロセスで先にキャッシュを作成してください。同じ名前でモデルを差し替える場合も含め、モデルの内容、プロファイル設定、ONNX Runtime・TensorRT の版、または GPU を変更したら新しいキャッシュ先を指定してください。

`TensorRTGraph=true` は基本形式（float / u8）と token 形式で使えます。`TensorRT=true`、`NNBatchSize > 1` と CUDA 12 runtime（Linux は `libcudart.so.12`、Windows は `cudart64_12.dll`）が必要です。モデル全体を TensorRT に割り当てられる必要があります。満杯のバッチ専用のセッションと GPU buffer を確保し、埋めた後の実行幅（`NNMinBatchSize` を含む）が満杯に達しないバッチは通常の TensorRT セッションで実行します。`TensorRTPadToGraph=true` では先頭の局面を複製して満杯にし、実局面の出力だけを返します。実行幅を広げると、同じ局面でも数値に差が出る場合があります。追加の VRAM を使用するため、特に複数のエンジンが同じ GPU を使う場合は、速度とメモリ使用量を確認してください。

`CudaTF32` は `true` / `false` を受理し、変更時はモデルと cache を再構築します。厳密な FP32 出力の照合には `CudaTF32=false` と `TensorRT=false` を使います。runtime の既定 precision は TF32 を許可する場合があるため、同じ float32 入出力でも CPU と差が出ることがあります。

Unix では正常終了時に探索 worker を stop / join し、session を破棄して標準出力・標準エラーを
flush した後、`_exit` で終了します。ORT の process-global なライブラリ終了処理を回避するためです。
致命的なエラーは非0の終了コードを返します。Unix 以外では通常のプロセス終了処理を使用します。

### 手番開始の診断

`DebugMessage=true` では、本探索の `bestmove` の直前に `info string turn_start` を 1 行出します。`mode` は通常の探索が `go`、通常 ponder の的中と外れが `ponder_hit`・`ponder_miss`、確率 ponder が `stochastic_hit`・`stochastic_miss` です。miss は旧 ponder を止めて次の `go` を実行したときに出ます。ponder 単体の終了にはこの行を出しません。

```text
info string turn_start mode=stochastic_miss ponder_go_us=-50000 ponderhit_us=- stop_us=0 position_us=100 go_us=120 stop_notified_us=90 old_inference_ready_us=410 old_apply_us=455 join_us=500 root_prepare_us=580 root_ready_us=850 first_leaf_us=930 first_submit_us=1000 first_ready_us=1400 start_compaction_us=250 inherited_visits=72 go_wait_us=380 go_prepare_us=350 start_to_ready_us=1280 old_inference_wait_us=320 search_stop_us=- inference_status=ok old_inference_status=ok
```

時刻は単調時計で取得したマイクロ秒単位の相対値です。基準は通常探索が `go`、hit が `ponderhit`、miss が先行する `stop` の受信です。`stop` が省略された miss は `go` が基準です。基準以前の時刻は負の値、該当するイベントがない欄は `-` で表示します。

| 欄 | 意味 |
| --- | --- |
| `ponder_go_us`・`ponderhit_us`・`stop_us`・`position_us`・`go_us` | 入力を受信した時刻。 `position_us` は旧探索の合流を伴う手番で記録 |
| `stop_notified_us`・`old_inference_ready_us`・`old_apply_us`・`join_us` | 旧探索への停止通知、通知後の最後の推論完了と最後の木への結果反映、旧探索スレッドの合流 |
| `root_prepare_us`・`root_ready_us` | 履歴照合・木の準備の開始と根の確定 |
| `first_leaf_us`・`first_submit_us`・`first_ready_us` | 最初の葉選択の開始、新しい推論を最初に投入した時刻と、その推論が成功した時刻。同期スカラー推論では評価器の呼び出し直前（評価器内の入力生成を含む）、スロットではチャネルへの投入処理直前が境界です。キャッシュヒットでは推論時刻は埋まりません |
| `start_compaction_us`・`inherited_visits` | 探索開始時の共有 arena 詰め直しに費やした時間と、確定した根の継承訪問数 |
| `go_wait_us`・`go_prepare_us` | `go`（hit では `ponderhit`）受信時に残っていた旧探索の合流待ちと、受信・合流の遅い方から根確定までの準備時間 |
| `start_to_ready_us` | `go`（hit では `ponderhit`）受信から最初に投入した推論の完了まで |
| `old_inference_wait_us` | 停止通知から旧探索の最後の推論完了まで。計測対象の旧探索で、停止後に完了した推論がなければ `0` |
| `inference_status`・`old_inference_status` | 本探索と旧探索それぞれで、推論の投入・実行に失敗があれば `failed`、すべて成功なら `ok`、推論の投入がなければ `-` |
| `search_stop_us` | この行を出す本探索を終わらせる `stop` の受信時刻 |
