# 訳の用語集 (en・zh-CN・zh-TW)

rshogi の利用者向け文書 ([targets.txt](targets.txt)) と、ラム将棋 (ramu-shogi) の画面の訳で共通に使う用語集。
訳語を替えるときはこの表を先に直し、既存の訳にも反映する。

方針:
- 標準の技術用語・プロトコル名 (USI・CSA・NNUE・SPRT・Elo・MCTS・df-pn・SFEN・PV・ONNX・TensorRT など) は訳さない。
- 日本語の表記の揺れは 1 つの訳語にまとめる (持ち駒/持駒、成る/成り、玉/玉将/王将)。
- 英語では将棋の用語・駒の名前は文中で小文字にする (見出し・画面のラベルを除く)。
- zh-TW は zh-CN の字形変換にせず、台湾の語彙で書く (檔案/文件、搜尋/搜索、預設/默认、資料/数据)。
- 「注記」は訳し分けの条件と、初出で添える説明を書く。
- 製品名「ラム将棋」は en・zh-CN・zh-TW とも `Ramu Shogi` (中国語でも訳さない)。

## 将棋の規則と局面

| 日本語 | en | zh-CN | zh-TW | 注記 |
| --- | --- | --- | --- | --- |
| 将棋 | shogi | 将棋 | 將棋 | Kept as established loanword in English; lowercase in prose. |
| 盤 | board | 棋盘 | 棋盤 | |
| 駒 | piece | 棋子 | 棋子 | |
| 玉 (王将) | king | 玉将 | 玉將 | When describing the characters written on the pieces, keep the actual 王将 / 玉将 (王將 / 玉將). |
| 飛車 | rook | 飞车 | 飛車 | |
| 角 | bishop | 角行 | 角行 | |
| 金 | gold general | 金将 | 金將 | Shorten to "gold" in compact UI or compounds. |
| 銀 | silver general | 银将 | 銀將 | Shorten to "silver" in compact UI or compounds. |
| 桂 | knight | 桂马 | 桂馬 | |
| 香 | lance | 香车 | 香車 | |
| 歩 | pawn | 步兵 | 步兵 | |
| 成駒 | promoted piece | 升变棋子 | 升變棋子 | |
| 竜 (龍王) | dragon | 龙王 | 龍王 | Also "promoted rook" or "dragon king" in formal rule explanations. |
| 馬 (龍馬) | horse | 龙马 | 龍馬 | Also "promoted bishop" or "dragon horse" in formal rule explanations. |
| と金 | promoted pawn | 成步 | 成步 | Also "tokin" (en); "成步（と金）" on first use in zh. |
| 先手 | sente | 先手 | 先手 | Capitalize as Sente in UI labels. SFEN side field: b = sente. |
| 後手 | gote | 后手 | 後手 | Capitalize as Gote in UI labels. SFEN side field: w = gote. In handicap games the side giving the handicap (上手 uwate) moves first. |
| 手番 | turn | 轮到谁走 | 輪到誰下 | For the SFEN field use "side to move" / 行棋方 / 輪到哪一方. 回合 is avoided (reads as a round). |
| 手番側 | side to move | 行棋方 | 輪到哪一方 | |
| 持ち駒 | piece in hand | 持驹 | 持駒 | Use "pieces in hand" (plural) or "Hand" in compact UI labels. |
| 駒台 | piece stand | 驹台 | 駒台 | |
| 成る | promote | 升变 | 升變 | |
| 成り | promotion | 升变 | 升變 | Use "Promote" in UI confirmation prompts. |
| 不成 | no promotion | 不升变 | 不升變 | For the move choice. Button: "Don't promote". Piece state: "unpromoted". |
| 打つ (駒打ち) | drop | 打入 | 打入 | Used as both verb ("drop a piece") and noun ("a drop") in English. |
| 指し手 | move | 着法 | 棋步 | |
| 合法手 | legal move | 合法着法 | 合法棋步 | |
| 王手 | check | 将军 | 將軍 | |
| 詰み | checkmate | 将死 | 將死 | USI `info score mate N` = "mate in N plies", negative = "mated in N plies"; keep `go mate` / `checkmate` as is. |
| 不詰 | no forced mate | 无强制将死 | 無強制將死 | USI `checkmate nomate`; distinguish from `checkmate timeout` (no result in time). |
| 詰将棋 | tsumeshogi | 诘将棋 | 詰將棋 | Established romaji in English; also "mating problem". |
| 最短手順 | shortest sequence | 最短走法序列 | 最短走法順序 | In mate search: shortest mating sequence / 最短将死路线 / 最短將死路線. |
| 正解手順 | solution line | 解题走法 | 解題走法 | As a heading: Solution / 解答 / 解答. |
| 合駒 | interposition | 合驹 | 合駒 | Also "interposing piece" (en); "合驹 / 合駒" is established in Chinese shogi. |
| 無駄合 | futile interposition | 无用合驹 | 無用合駒 | An interposition that is captured and only lengthens the mate. |
| 打ち歩詰め | pawn-drop mate | 打步诘 | 打步詰 | Also "uchifuzume". |
| 二歩 | nifu | 二步 | 二步 | First use (en): "nifu (two unpromoted pawns on the same file)". |
| 千日手 | fourfold repetition | 千日手 | 千日手 | Often "sennichite" or "repetition" in shogi apps. |
| 連続王手の千日手 | perpetual check | 连续将军造成的千日手 | 連續將軍造成的千日手 | In rule text state that the checking side loses. |
| 持将棋 | impasse | 持将棋 | 持將棋 | Also "jishogi" in romaji. |
| 入玉 | entering king | 入玉 | 入玉 | |
| 入玉宣言 | entering king declaration | 入玉宣言 | 入玉宣言 | The act of declaring (USI `bestmove win`, CSA `%KACHI`); the win is judged by the GUI / server. |
| 宣言勝ち | win by declaration | 宣言胜 | 宣言勝 | |
| 24 点法 | 24-point rule | 24点法 | 24點法 | |
| 27 点法 | 27-point rule | 27点法 | 27點法 | First use: "27-point entering-king declaration rule" (CSA: sente needs 28, gote 27). |
| 局面 | position | 局面 | 局面 | |
| 初期局面 (平手) | starting position | 初始局面 | 初始局面 | When 平手 is explicit: standard starting position / 无让子的初始局面 / 無讓子的初始局面. |
| 駒落ち | handicap | 让子 | 讓子 | |
| 反転局面 | flipped position | 翻转局面 | 翻轉局面 | Say what changes: 180°-rotated with sides swapped, or left-right mirror (左右镜像 / 左右鏡像). |
| 手数 | move count | 手数 | 手數 | 1 move = one side's move (1 ply). SFEN number = move number of the next move. Search depth: plies. |
| 棋譜 | game record | 棋谱 | 棋譜 | Also "kifu" in shogi-specific contexts. |
| 投了 | resignation | 认输 | 認輸 | Use "Resign" on UI action buttons. |
| 勝ち | win | 胜 | 勝 | Use "胜利 / 勝利" in full sentences or status banners. |
| 負け | loss | 负 | 負 | Result banner: 落败 (zh-CN) / 落敗 (zh-TW); avoid 失败 (reads as an error). |
| 引き分け | draw | 和棋 | 和局 | |

## 対局と時間

| 日本語 | en | zh-CN | zh-TW | 注記 |
| --- | --- | --- | --- | --- |
| 対局 | game | 对局 | 對局 | Use "match" for a multi-game series or engine test match. |
| 対局者 | player | 对局者 | 對局者 | |
| 対局サーバー | game server | 对局服务器 | 對局伺服器 | |
| 連続対局 | consecutive games | 连续对局 | 連續對局 | Use "continuous play" for client auto-rematch mode. |
| 持ち時間 | main time | 基本用时 | 基本時間 | Remaining time: 剩余时间 / 剩餘時間. Whole rule: time control / 计时规则 / 計時規則. |
| 秒読み | byoyomi | 读秒 | 讀秒 | Established Japanese loanword in English shogi and go. |
| 加算 (フィッシャー) | increment | 加秒 | 加秒 | Use "Fischer increment" when naming the timing rule. |
| 切れ負け | sudden death | 包干制 | 固定總時限 | Explain on first use: no byoyomi or increment (无读秒、无加秒 / 無讀秒、無加秒). |
| 時間切れ | loss on time | 超时判负 | 超時判負 | For a game result (CSA `%TIME_UP`). Communication / search time limits: timeout / 超时 / 逾時. |
| 先読み (相手の手番中の思考、ponder) | pondering | 在对手回合预先搜索 | 在對手回合預先搜尋 | Keep `ponder` / `go ponder` / `ponderhit` as is. The move after `bestmove … ponder` is the predicted reply (预计的对手应手 / 預測的對手應手). |
| 観戦 | spectate | 观战 | 觀戰 | Use "spectating" as a noun or "Watch" in UI buttons. |
| 再接続 | reconnect | 重新连接 | 重新連線 | Use "reconnection" as a noun. |
| 中断 | stop / suspend | 中断 | 中斷 | Stop search: stop search / 停止搜索 / 停止搜尋. Resumable: suspend game / 暂停对局 / 暫停對局. Abort: abort game / 取消对局 / 取消對局. |
| レーティング | rating | 等级分 | 等級分 | |
| トリップ (floodgate のパスワードの一部) | trip | 识别字符串（trip） | 識別字串（trip） | The string after the comma in the floodgate password. |
| 戦績 | results | 战绩 | 戰績 | Use win–draw–loss record when draws are counted; never "game record" (= 棋譜). |

## 定跡と評価

| 日本語 | en | zh-CN | zh-TW | 注記 |
| --- | --- | --- | --- | --- |
| 定跡 | opening book | 开局库 | 開局庫 | For engine data. Human opening study: opening / opening theory (never joseki). |
| 定跡手 | book move | 开局库着法 | 開局庫棋步 | |
| 定跡ファイル | book file | 开局库文件 | 開局庫檔案 | |
| 出口 (定跡を抜けた局面) | book exit | 离开开局库后的首个局面 | 離開開局庫後的第一個局面 | First use; later "book exit" / 出库局面 / 出庫局面 is fine as the tool's short name. |
| 評価値 | evaluation score | 评估值 | 評估值 | Shorten to "eval" or "score" in compact UI labels. |
| 評価関数 | evaluation function | 评估函数 | 評估函數 | |
| 勝率 | win rate | 胜率 | 勝率 | Predicted: win probability / 获胜概率 / 獲勝機率. With draws as half: score rate / expected score. |
| 読み筋 | principal variation | 主要变例 | 主要變例 | For USI `pv` (PV). A line a user reads: line / 推演走法 / 推演走法. |
| 最善手 | best move | 最佳着法 | 最佳棋步 | USI `bestmove` is "the move the engine returns" (also `bestmove resign` / `bestmove win`); do not imply proven best. |
| 候補手 | candidate move | 候选着法 | 候選棋步 | |
| 応手 | reply | 应手 | 應手 | Also "response" in prose. |
| 着手 | play a move | 走棋 | 下棋 | Played move vs candidates: played move / 实战着法 / 實戰棋步. |

## 探索とモデル

| 日本語 | en | zh-CN | zh-TW | 注記 |
| --- | --- | --- | --- | --- |
| 探索 | search | 搜索 | 搜尋 | |
| 反復深化 | iterative deepening | 迭代加深 | 逐層加深搜尋 | |
| 置換表 | transposition table | 置换表 | 置換表 | |
| 静止探索 | quiescence search | 静态搜索 | 寧靜搜尋 | zh-CN: add (quiescence search) on first use. |
| 枝刈り | pruning | 剪枝 | 剪枝 | |
| 節点 (ノード) | node | 节点 | 節點 | |
| 訪問数 | visit count | 访问次数 | 走訪次數 | |
| 証明数 | proof number | 证明数 | 證明數 | |
| 反証数 | disproof number | 反证数 | 反證數 | |
| 全幅探索 | full-width search | 全宽搜索 | 全寬搜尋 | |
| 方策 (policy) | policy | 策略 | 策略 | |
| 価値 (value) | value | 价值 | 價值 | |
| 推論 | inference | 推理 | 推論 | |
| モデル | model | 模型 | 模型 | |
| 教師データ | training data | 训练数据 | 訓練資料 | When the labels matter: labeled training data / 带标签的训练数据 / 有標註的訓練資料. |
| 学習 | training | 训练 | 訓練 | Use "learning" in compounds such as "reinforcement learning". |
| 特徴集合 | feature set | 特征集 | 特徵集 | |
| 活性化関数 | activation function | 激活函数 | 活化函數 | |
| 量子化 | quantization | 量化 | 量化 | |
| 層 | layer | 层 | 層 | |

## ソフトウェア一般

| 日本語 | en | zh-CN | zh-TW | 注記 |
| --- | --- | --- | --- | --- |
| ビルド | build | 构建 | 建置 | |
| 実行ファイル | executable | 可执行文件 | 執行檔 | |
| バイナリ | binary | 二进制文件 | 二進位檔 | Use "二进制 / 二進位" as an adjective. |
| 設定ファイル | configuration file | 配置文件 | 設定檔 | Shorten to "config file" in informal docs or CLI help. |
| 環境変数 | environment variable | 环境变量 | 環境變數 | |
| 既定値 | default value | 默认值 | 預設值 | Shorten to "default" in tables or UI labels. |
| オプション | option | 选项 | 選項 | |
| 台帳 (記録を積み上げるファイル) | ledger | 台账 | 紀錄冊 | Cumulative/append-only record file; use "manifest" if indexing files. |
| 元データ | source data | 源数据 | 來源資料 | Raw / unprocessed: raw data / 原始数据 / 原始資料. |
| キャッシュ | cache | 缓存 | 快取 | |
| メモリ | memory | 内存 | 記憶體 | |
| スレッド | thread | 线程 | 執行緒 | |
| ログ | log | 日志 | 日誌 | |
| ラム将棋 | Ramu Shogi | Ramu Shogi | Ramu Shogi | Product name; never translated. |
