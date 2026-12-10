<!-- i18n-source: 599f3b5fa27e7f652e82db6697f1dbc31e36bc22 -->
[日本語](protocol-reference.md) | [English](protocol-reference.en.md) | [简体中文](protocol-reference.zh-CN.md) | **繁體中文**

# rshogi-csa-server 協定參考

本文件是 `rshogi-csa-server`（TCP / Cloudflare Workers 共用的 core crate）以及建構於其上的 `rshogi-csa-server-tcp` / `rshogi-csa-server-workers` 所採用的 CSA 協定方言使用者參考手冊。目的在於讓 OSS 使用者能一覽「從 CSA client 連線到 rshogi-oss 時，可以傳送什麼以及會回傳什麼」，並附上實作位置（檔案 + symbol 名稱）。

實作位置以 **symbol 名稱而非行號**（`file::function` / `file::Type::method` / `file::module`）標示。由於行號會隨著程式碼修改而過時，因此不予記載。若想從 symbol 名稱反查行號，可使用 `rg "fn parse_command\("` 等指令進行 grep。

`*` 標記代表本儲存庫的獨有擴充，`**` 標記代表在本儲存庫的獨有擴充中，刻意偏離 CSA v1.2.1 標準相容範圍的項目（為相容 Floodgate 系統而新增）。

## 1. 本文件的範圍

| 包含 | 不包含 |
|---|---|
| 本儲存庫對標準 CSA 指令（LOGIN / AGREE / Move / TORYO / KACHI / CHUDAN）的接受範圍 | 協定設計的會議紀錄與歷史沿革 |
| x1 擴充指令（`%%WHO`～`%%FLOODGATE rating`）與回應 framing | 個別營運環境的參數與 URL |
| 本儲存庫獨有擴充（`Reconnect_Token` / `BEGIN Reconnect_State` / Lobby `MATCHED`） | Floodgate 選擇性加入 gate 的營運方式（另見其他文件） |
| 各指令的實作位置（檔案 + symbol 名稱） | TCP / Workers 的部署步驟（另見其他文件） |

CSA 協定的一般規格與原版 Floodgate 的營運方式請見 §2 的外部參考，本文件僅將「本儲存庫實作所接受與回傳的語彙」作為契約來說明。

## 2. 外部規格參考

本儲存庫的實作以下列公開規格與相容實作為基礎。在解讀標準指令時，若遇到本儲存庫未記載的細節（例如 `T<units>` 的表示法或 `Game_Summary` 的必要鍵順序），請參考這些第一手來源。

| 類別 | 名稱 | 主要用途 |
|---|---|---|
| 公開規格 | CSA 通訊協定（[`computer-shogi.org/protocol`](http://www2.computer-shogi.org/protocol/)） | LOGIN / Game_Summary / 棋步 token 的第一手規格 |
| 相容實作 | Ruby [shogi-server](https://github.com/TadaoYamaoka/shogi-server) | x1 擴充（`%%WHO` 等）及相當於 Floodgate 的配對實作行為參考 |
| 相容營運 | Floodgate（`wdoor.c.u-tokyo.ac.jp`） | 用於確認連線的代表性公開伺服器。本儲存庫雖為獨立伺服器實作，但 `%%FLOODGATE history` / `%%FLOODGATE rating` / Lobby 配對皆遵循其營運慣例 |

## 3. wire format 概觀

- 採用以行為單位的格式。1 則訊息 = 1 行。接收端同時接受 CR 與 LF。傳送端的行尾換行符號依 frontend 而異：
  - **TCP**：附加 CRLF（`\r\n`）（[`crates/rshogi-csa-server-tcp/src/transport.rs`](../../crates/rshogi-csa-server-tcp/src/transport.rs) 的 `TcpTransport::send_line`）。
  - **Workers**：僅附加 LF（`\n`）（`crates/rshogi-csa-server-workers/src/game_room.rs::send_line`、`crates/rshogi-csa-server-workers/src/lobby.rs::send_line` 的薄層包裝函式）。
- 單行解析由 [`crates/rshogi-csa-server/src/protocol/command.rs`](../../crates/rshogi-csa-server/src/protocol/command.rs) 的 `parse_command` 負責，用戶端傳送內容的組裝則由同一檔案的 `serialize_client_command` 負責。兩者透過測試確保所有主要變體皆滿足 roundtrip 性質 `parse_command(serialize(c)) == c`（`command.rs::tests::parse_then_serialize_then_parse_is_stable_for_all_variants`）。
- 空行（僅含換行符號）為 keep-alive（`ClientCommand::KeepAlive`）。
- 伺服器 → 用戶端的回應混合了兩種格式：CSA 標準回應（例如 `LOGIN:alice OK` / `START:<game_id>`），以及 x1 擴充所引入的 `##[<TAG>] ... ##[<TAG>] END`。`##` 前綴為本儲存庫擴充，`#` 前綴（`#WIN` 等）則為 CSA 標準終局代碼。

## 4. 標準 CSA 指令 (client → server)

全部由 `command.rs::parse_command` 接受。

| 指令行 | 是否接受 | 備註 |
|---|---|---|
| `LOGIN <name> <password>` | ✅ | 以一般模式參加對局。密碼儲存方式與 shogi-server 相容（[`crates/rshogi-csa-server-tcp/src/auth.rs`](../../crates/rshogi-csa-server-tcp/src/auth.rs)） |
| `LOGIN <name> <password> x1` | ✅ | 請求 x1 擴充模式（`command.rs::parse_command` 內的 x1 token 分支）。在 **TCP** 中，僅有設定此旗標的工作階段會接受 `%%WHO` / `%%LIST` 等 global query 指令（TCP `server.rs::run_waiter`）。**Workers** 本身既不儲存也不參考 `x1` 旗標，因此無論有無此旗標，皆未串接 global query 指令（詳見 §5） |
| `LOGIN <name> <password> reconnect:<game_id>+<token>` `**` | ✅ | 重新連線路徑（§9.1）。與 `x1` 互斥（皆位於 `parse_command` 的同一分支） |
| `LOGOUT` | ✅ | 拒絕多餘的 token |
| `AGREE [<game_id>]` | ✅ | 省略 `<game_id>` 時為 `None` |
| `REJECT [<game_id>]` | ✅ | 同上 |
| `<sign><from><to><PT>[,T<units>][,'<comment>]` | ✅ | 棋步。以開頭 `+`/`-` 判定先後手。`'<comment>` 為 Floodgate 擴充註解（PV 等）。**為相容 CSA 而接受 `T<units>`，但不會反映到伺服器計時器**：經過時間由 `crates/rshogi-csa-server/src/game/room.rs::GameRoom::handle_move` 依伺服器端的 `now_ms - move_started_at` 計算。`command.rs::parse_move` 僅擷取 `<token>` 與 `'<comment>` |
| `%TORYO` / `%KACHI` / `%CHUDAN` | ✅ | 認輸 / 入玉宣言 / 中斷 |
| 空行 | ✅ | keep-alive（`ClientCommand::KeepAlive`） |

伺服器 → 用戶端的標準回應與本儲存庫中的實作位置（以函式 / 型別名稱標示）：

| 回應 | 意義 | 產生位置 |
|---|---|---|
| `LOGIN:<echo> OK` | 驗證成功（加入新對局的路徑）。`<echo>` 在 **TCP 中為 bare `<handle>`**（`crates/rshogi-csa-server-tcp/src/server.rs::handle_connection` 送出的 LOGIN 成功回應），在 **Workers 中則將 LOGIN 行收到的 `<handle>+<game_name>+<color>` raw 輸入原樣 echo**（從 `crates/rshogi-csa-server-workers/src/game_room.rs::GameRoom::handle_login` 呼叫 [`crates/rshogi-csa-server-workers/src/session_state.rs`](../../crates/rshogi-csa-server-workers/src/session_state.rs) 的 `LoginReply::Ok::to_line`）。重新連線路徑的 echo 規則請參閱 §9.1（僅 Workers 會正規化顏色 token） | TCP `server.rs::handle_connection` / Workers `session_state.rs::LoginReply` |
| `LOGIN:incorrect [<reason>]` | 驗證失敗。`<reason>` 為本儲存庫擴充，會回傳 `unknown_game_name` / `already_logged_in` / `rate_limited retry_after=<sec>` / `reconnect_rejected` / `reconnect_already_resumed` / `reconnect_aborted` / `handle_auth_failed` `*`（`handle_auth_failed` **僅限 Workers**，於 `WORKERS_HANDLE_AUTH` whitelist [#664](https://github.com/SH11235/rshogi/issues/664) 中已註冊 handle 的 password SHA256 不符時，或環境變數中的 JSON 設定無效而採 fail-closed 全部 reject 時回傳。TCP 端不會回傳此 reason） | TCP `server.rs::handle_connection` 的各拒絕路徑（handle 解析失敗 / `parse_handle` 失敗 / `clock_presets` 不符）與重新連線路徑 `server.rs::handle_reconnect_request`；Workers `game_room.rs::enforce_handle_auth` / `lobby.rs::enforce_lobby_handle_auth`（`handle_auth_failed`） |
| `START:<game_id>` | 雙方 AGREE 後的對局開始通知 | `crates/rshogi-csa-server/src/game/room.rs::GameRoom::handle_agree` |
| `REJECT:<game_id>` | 任一方執行 REJECT | TCP `server.rs::drive_game_inner` 中 AGREE 結果為 false 的路徑（依 `server.rs::wait_both_agree` 的回傳值分支） |
| `<token>,T<units>` | 單步棋的 broadcast（傳送給各 client 與觀戰者）。`T<units>` 為伺服器端 `room.rs` 計算出的經過時間，依 `Game_Summary` 的 `Time_Unit` 單位無條件捨去後的數值 | `room.rs::GameRoom::handle_move`（建立 broadcast 行）、TCP `server.rs::parse_move_broadcast`（接收端輔助函式） |
| `##[CLOCK] {"black_remaining_ms":<ms>,"white_remaining_ms":<ms>,"side_to_move":"sente"\|"gote","ply":<n>}` `*` | **僅限 Workers 觀戰者**。對於每個推進棋盤局面的 `<token>,T<units>`，若附帶 `'<comment>` 行則緊接於其後，若無則緊接於棋步之後，傳送伺服器計時器剩餘的基本時間（ms）與下一步輪到哪一方。`ply` 與該棋步的值相同。viewer 每手以此值重新同步本機 countdown 的 anchor，防止因未滿 `T<units>` 單位的無條件捨去或通訊延遲所造成的累積誤差。既有 client 可將其視為未知的 `##[...]` 行而忽略。不會傳送給對局者與 TCP frontend | Workers `game_room.rs::GameRoom::dispatch_broadcasts` / `spectator_snapshot.rs::build_spectator_clock_update` |
| `'<comment>` | **觀戰者專用**的附加行。將緊接在前的 `<token>,T<units>` 所附帶的 Floodgate 評估值註解（`* <eval> <pv...>` 等）以單行形式僅推播給對局者以外的觀戰者（`BroadcastTarget::Spectators`）。不傳送給對局者，是為了避免引擎分析外洩給對手。與棋步行在同一個 ply 傳送，既有 viewer client 具備忽略以 `'` 開頭行的相容性。若棋步沒有註解，則不會輸出此行 | `room.rs::GameRoom::apply_move`（棋步附帶 comment 時加入）、Workers `game_room.rs::dispatch_broadcasts`→`send_to_spectators` / TCP `server.rs::dispatch`（兩者皆走 Spectators 路徑） |

## 5. x1 擴充指令一覽

CSA 標準之外的 `%%` 系列擴充指令。接受條件依 frontend 而異：

- **TCP**：僅接受已完成 `LOGIN ... x1` 的工作階段。`crates/rshogi-csa-server-tcp/src/server.rs::run_waiter` 會將
  非 x1 waiter 送出的 `%%` 系列輸入視為斷線處理。
- **Workers**：不儲存也不檢查 `x1` 旗標，由 `crates/rshogi-csa-server-workers/src/game_room.rs` 的
  `GameRoom::handle_player_control_command` / `GameRoom::handle_spectator_line` 路徑
  直接處理 `parse_command` 的結果。用戶端即使不傳送 `LOGIN ... x1`，
  也可使用下表中 Workers 支援的指令。

回應 framing 在各 frontend 間一致，**除了 `%%VERSION` 之外**，所有回應皆遵循 §6 的
`##[<TAG>] ... ##[<TAG>] END` 契約。僅有 `%%VERSION` 為單行回應
（`##[VERSION] <impl> <ver>`），不帶 `END` 結尾行（`info.rs::version_lines`
僅回傳 1 行），因此用戶端在處理 `%%VERSION` 的回應時，讀取 1 行即視為結束。

實作方面，parse 端位於 `command.rs::parse_x1`，回應行產生端則位於
[`crates/rshogi-csa-server/src/protocol/info.rs`](../../crates/rshogi-csa-server/src/protocol/info.rs) 與各 frontend 的工作階段迴圈
（[`crates/rshogi-csa-server-tcp/src/server.rs`](../../crates/rshogi-csa-server-tcp/src/server.rs)、[`crates/rshogi-csa-server-workers/src/game_room.rs`](../../crates/rshogi-csa-server-workers/src/game_room.rs)）。

**frontend 支援一覽**：x1 指令的 parse 本身集中在 core crate（上述
`parse_x1`），但**實際上回應哪些指令則由各 frontend 獨立決定**。
由於 Workers 採用僅限於單一對局室的 DO 架構，因此並未串接 global query 系列
（`%%WHO` / `%%LIST` / `%%SHOW` / `%%VERSION` / `%%HELP` / `%%FLOODGATE ...`）。

| 指令 | 說明 | TCP | Workers | 回應行產生 |
|---|---|---|---|---|
| `%%WHO` | 目前登入中的玩家清單。依 name 升冪輸出 `##[WHO] <name> <status>`，結尾為 `##[WHO] END` | ✅ | ❌ | `info.rs::who_lines` |
| `%%LIST` | 進行中的對局清單。`##[LIST] <game_id> <black> <white> <game_name> <started_at>` + END | ✅ | ❌ | `info.rs::list_lines` |
| `%%SHOW <game_id>` | 單一對局的摘要。未註冊時回傳 `##[SHOW] NOT_FOUND <game_id>` 後接 END | ✅ | ❌ | `info.rs::show_lines` |
| `%%MONITOR2ON <game_id>` | 訂閱觀戰（開始接收 broadcast）。回應 `##[MONITOR2] BEGIN <id>` / 不存在時 `##[MONITOR2] NOT_FOUND <game_id>` / 重複訂閱時 `##[MONITOR2] BUSY <game_id>`。`<id>` 在 **TCP 中為請求的 `<game_id>`**，在 **Workers 中為 `monitor_id`（若有 active_game_id 則採用該值，無則為 `room_id`）**。**Workers 的 snapshot 內容**（`BEGIN`～`END` 間）會在 Game_Summary 區塊之後，以 `<token>,T<units>` 格式（`T<units>` 由 `at_ms` 的差值重新計算）逐手送出，附帶註解的棋步會緊接著補上 1 行 `'<comment>`（格式與即時 broadcast 的觀戰者專用註解行相同）。已終局的 DO 會在末尾附上結果代碼行（`#RESIGN` 等） | ✅ | ✅（spectator 路徑） | TCP `server.rs` 的 `ClientCommand::Monitor2On` arm / Workers `game_room.rs::GameRoom::handle_spectator_line` 的 `Monitor2On` arm，snapshot 內容為 `spectator_snapshot.rs::build_spectator_snapshot` |
| `%%MONITOR2OFF <game_id>` | 取消訂閱觀戰。回應 `##[MONITOR2OFF] <id>` + END（`<id>` 規則與 §MONITOR2ON 相同：TCP 為 `<game_id>`，Workers 為 `monitor_id`）。在 Workers 中若傳入未註冊的 `<game_id>`，設有回傳 `##[MONITOR2OFF] NOT_FOUND <requested>` + END 的處理路徑 | ✅ | ✅（spectator 路徑） | TCP `server.rs` 的 `Monitor2Off` arm / Workers `game_room.rs::GameRoom::handle_spectator_line` 的 `Monitor2Off` arm |
| `%%CHAT <message>` | 向房間內廣播聊天訊息。回應 `##[CHAT] OK <game_id>` / 未觀戰時 `##[CHAT] NOT_MONITORING`（broadcast 格式為 `##[CHAT] <handle>: <message>`） | ✅ | ✅（player + spectator） | TCP `server.rs` 的 `Chat` arm / Workers `game_room.rs` 的 `Chat` arm（player + spectator 路徑） |
| `%%VERSION` | 實作名稱 + 版本，共 1 行。`##[VERSION] rshogi-csa-server <CARGO_PKG_VERSION>`。**與其他 x1 回應不同，不含 END 結尾行**（§6 的例外） | ✅ | ❌ | `info.rs::version_lines` |
| `%%HELP` | 可接受的指令清單（統一維持 `advertise == accept`） | ✅ | ❌ | `info.rs::help_lines` |
| `%%SETBUOY <game_name> <moves...> <count>` | 註冊 Buoy。**必須具備 admin 權限**：TCP 端以 `config.admin_handles` 進行 handle equality 比對，Workers 端須在同一 session 中先通過 `%%ADMIN <token>`（[#621](https://github.com/SH11235/rshogi/issues/621)、[`admin_auth.md`](admin_auth.md)）。回應 `##[SETBUOY] OK <buoy> <count>` / `PERMISSION_DENIED` / `ERROR <buoy> <reason>` | ✅ | ✅（player 路徑） | TCP `server.rs` 的 `SetBuoy` arm / Workers `game_room.rs::GameRoom::handle_player_control_command` 的 `SetBuoy` arm |
| `%%DELETEBUOY <game_name>` | 刪除 Buoy。必須具備 admin 權限（Workers 必須先通過 `%%ADMIN <token>`，[`admin_auth.md`](admin_auth.md)）。回應 `##[DELETEBUOY] OK/PERMISSION_DENIED/ERROR` | ✅ | ✅（player 路徑） | TCP `server.rs` 的 `DeleteBuoy` arm / Workers `game_room.rs` 的 `DeleteBuoy` arm |
| `%%ADMIN <token>` `*`（僅限 Workers） | 在同一 session 內提升為 admin 權限（[#621](https://github.com/SH11235/rshogi/issues/621)）。將 `token` 與 `ADMIN_API_TOKEN`（Cloudflare secret）進行 constant-time 比對，一致時回傳 `##[ADMIN] OK`，其餘情況（token 不一致 / 未設定 secret / 缺少 token 欄位）一律回傳 `##[ADMIN] PERMISSION_DENIED`（不洩漏是否辨識出 admin command 或 configured 狀態）。於 session close 時失效。詳情請參閱 [`admin_auth.md`](admin_auth.md) | ❌（TCP 另由 `admin_handles` 管理） | ✅（player 路徑） | Workers `admin_auth.rs::parse_admin_line` + `game_room.rs::handle_admin_elevation` |
| `%%GETBUOYCOUNT <game_name>` | 查詢 Buoy 剩餘次數。回應 `##[GETBUOYCOUNT] <buoy> <n>` / `NOT_FOUND` / `ERROR` | ✅ | ✅（player 路徑） | TCP `server.rs` 的 `GetBuoyCount` arm / Workers `game_room.rs` 的 `GetBuoyCount` arm |
| `%%FORK <source_game> [<buoy_name>] [<nth_move>]` | 從過去的對局衍生 buoy。包含歧義消解規則：若第 2 個 token 為數字，則解讀為 `nth_move`（請參閱 `command.rs::ClientCommand::Fork` 的 doc 註解） | ✅ | ✅（player 路徑） | TCP `server.rs` 的 `Fork` arm / Workers `game_room.rs` 的 `Fork` arm |
| `%%FLOODGATE history [N]` `*` | 最近 N 筆 Floodgate 對局紀錄。省略 `limit` 時由 frontend 端補上 10 筆 | ✅ | ❌ | `info.rs::floodgate_history_lines` |
| `%%FLOODGATE rating <handle>` `*` | 單一玩家的 rate / wins / losses / last_game_id / last_modified | ✅ | ❌ | `info.rs::floodgate_rating_lines` |

TCP 的 `%%CHAT` 包含附帶 handle 名稱的傳送行與末尾的 CR 在內，最多接受 64 KiB。
條件為以 UTF-8 的 byte 數計算 `message.len() + handle.len() + 12 <= 65536`。
超過時會向傳送者回傳 `##[CHAT] TOO_LONG`、`##[CHAT] END`，不會截斷訊息內容，也不會傳送。
傳送者與其他觀戰者的連線皆會維持。此上限僅套用於 TCP frontend。

`%%HELP` 依循 `advertise == accept` 原則實作，`%%HELP` 的單行摘要會與
本表列出的指令始終保持一致（`info.rs::help_lines` 的清單與
`command.rs::parse_x1` 的 `match` 分支透過 `info.rs::tests::help_lines_cover_currently_wired_commands`
相互綁定）。此外，由於僅 TCP frontend 會回應 `%%HELP`，在 Workers 中請勿將
`info::help_lines` 的 advertise list 直接視為 wire 契約。

## 6. 伺服器回應 framing

x1 擴充指令回應通用的 framing 規範：

- 回應由 1 行以上的內容與結尾行組成。
- 即使內容為空（例如：無觀戰中的對局，`%%LIST` 為 0 筆），結尾行也必定會輸出。
- 各回應具有 **framing key**，結尾行格式為「framing key 加上 ASCII 空白與 `END`
  的行」。framing key 通常為 `##[<TAG>]`，唯獨 `%%FLOODGATE`
  系列附帶固定後綴（`history` / `rating`），以 `##[FLOODGATE] history` /
  `##[FLOODGATE] rating` 整體作為 1 組 framing key。

| 指令 | framing key | 結尾行 |
|---|---|---|
| `%%WHO` / `%%LIST` / `%%SHOW` / `%%HELP` 等 | `##[<TAG>]` | `##[<TAG>] END` |
| `%%MONITOR2ON`（回應 tag 為 `MONITOR2`） | `##[MONITOR2]` | `##[MONITOR2] END` |
| `%%MONITOR2OFF` | `##[MONITOR2OFF]` | `##[MONITOR2OFF] END` |
| `%%FLOODGATE history [N]` | `##[FLOODGATE] history` | `##[FLOODGATE] history END` |
| `%%FLOODGATE rating <handle>` | `##[FLOODGATE] rating` | `##[FLOODGATE] rating END` |

`<TAG>`（= `##[ ... ]` 的內容）僅限 ASCII 大寫字母 + 數字 + `_`。透過「欄位值
不含 ASCII 空白」的契約（例如 `FloodgateHistoryEntry` 的各欄位），確保行
framing 不會被破壞，並由 `info.rs::floodgate_history_lines` /
`info.rs::floodgate_rating_lines` 中的 `debug_assert!` 予以保證。

**例外**：僅 `%%VERSION` 為單行回應（`##[VERSION] <impl> <ver>`），不帶結尾行
（`info.rs::version_lines` 僅回傳 1 行）。這是僅以 1 行回傳 Cargo.toml 版本的
輕量查詢，由於不具欄位結構而省略了 framing。用戶端只要對 `%%VERSION` 的回應
讀取 1 行即視為結束，並對其他 x1 指令持續讀取至上述 framing key 的結尾行為止，即可安全地
切分多行回應。

其他 `##` 前綴回應（上表以外的維運通知類）：

| 回應 | 用途 | 產生位置 |
|---|---|---|
| `##[NOTICE] server shutting down` `*` | TCP 伺服器 graceful shutdown 通知 | TCP `server.rs` 的 shutdown 路徑 |
| `##[NOTICE] session evicted by duplicate login` `*` | 重複登入時通知舊工作階段 | TCP `server.rs` 的 duplicate login 路徑 |
| `##[ERROR] buoy '<name>' exhausted` `*` | Buoy 剩餘次數為 0 時拒絕啟動 | TCP `server.rs` 的 buoy 啟動路徑 |
| `##[ERROR] scheduled match aborted: ...` `*` | 排程器造成的對局中止 | [`crates/rshogi-csa-server-tcp/src/scheduler.rs`](../../crates/rshogi-csa-server-tcp/src/scheduler.rs) |

## 7. Game_Summary 區塊

CSA v1.2.1 標準 `BEGIN Game_Summary` / `END Game_Summary` 的組裝邏輯集中於
[`crates/rshogi-csa-server/src/protocol/summary.rs`](../../crates/rshogi-csa-server/src/protocol/summary.rs)。

| 函式 | 用途 |
|---|---|
| `summary.rs::GameSummaryBuilder::build_for(you)` | 供對局者使用（含 `Your_Turn:`） |
| `summary.rs::GameSummaryBuilder::build_for_spectator(black_ms, white_ms)` `*` | 供觀戰者使用。不輸出 `Your_Turn:`，並在末尾加上 `Black_Time_Remaining_Ms:` / `White_Time_Remaining_Ms:` |
| `summary.rs::standard_initial_position_block` | 無讓子的初始局面 `BEGIN Position` ... `END Position` |
| `summary.rs::position_section_from_sfen` | 從任意 SFEN 產生 Position 區塊 |

`build_for` 會依下列順序輸出 CSA v1.2.1 標準項目：`Protocol_Version` →
`Protocol_Mode` → `Format` → `Declaration`（僅在 27點法時為 `Jishogi 1.1`）→
`Game_ID` → `Name+` → `Name-` →
`Your_Turn` → `Rematch_On_Draw` → `To_Move` → `BEGIN Time` ... `END Time` →
`BEGIN Position` ... `END Position` →（本儲存庫擴充）`Entering_King_Rule:` →
`Reconnect_Token:` →
`END Game_Summary`。輸出順序由 `summary.rs::tests::build_for_includes_required_csa_fields_in_order`
鎖定。

`Entering_King_Rule:` 擴充行會以 USI token
（`CSARule24` / `CSARule27` 等，`EnteringKingRule::to_usi`）宣告用於 `%KACHI` 判定的入玉規則。
由於 CSA 標準的 `Declaration:` 僅有 27點法的 token，因此為了準確傳達 24點法等規則，
系統始終會輸出此行。csa_client 會解析此行（若無則依 `Declaration:Jishogi 1.1` → 27點法判斷），
並在 config 未明確指定 `EnteringKingRule` 時，透過 `setoption` 注入給引擎。

## 8. 終局訊息

千日手是依據包含起始局面的完整對局歷史紀錄，當棋盤狀態、雙方持駒與輪到哪一方皆相同的局面第 4 次出現時進行裁定。即使週期超過 16 手也納入判定範圍。若在橫跨這 4 次出現的整個區間內，某一方所下的棋步全都是將軍，則判將軍方犯規負，且不會在第 1 或第 2 次循環就終局。若將軍在中途中斷，則判定為一般千日手。成立條件依據[日本將棋連盟對局規則 第 8 條、第 10 條第 10 項](https://www.shogi.or.jp/match/taikyoku_rules/)規定。

本伺服器對於一般千日手不進行重下，而是依既有規格以 `#DRAW` 結束對局。在 cold start 時，系統會以起始 SFEN 搭配重播所有棋步來還原歷史紀錄，因此若僅還原最終 SFEN，無法得到相同的裁定結果。不再採用過去「連續將軍 1 次循環即終局」以及「沿用搜尋用 16 手視窗」的做法。

終局訊息由 [`crates/rshogi-csa-server/src/game/result.rs`](../../crates/rshogi-csa-server/src/game/result.rs) 產生。傳送順序嚴格遵守 **「(a) 終局原因代碼 → (b) 勝敗代碼」**。對應關係定義於 `result.rs::GameResult::server_messages`：

| `GameResult` 變體 | 終局原因行 | 傳送給勝者 / 敗者 / 觀戰者 |
|---|---|---|
| `Toryo` (`%TORYO`) | `#RESIGN` | 勝者 `#WIN` / 敗者 `#LOSE` / 觀戰者 `#WIN` |
| `TimeUp` | `#TIME_UP` | 同上 |
| `IllegalMove` (Generic / Uchifuzume / IllegalKachi) | `#ILLEGAL_MOVE` | 同上 |
| `Kachi` (`%KACHI` 成立) | `#JISHOGI` | 同上 |
| `OuteSennichite` (連續將軍造成的千日手) | `#OUTE_SENNICHITE` | 同上（將軍方為敗者） |
| `Sennichite` (一般千日手) | `#SENNICHITE` | 向 All 傳送 `#DRAW` |
| `MaxMoves` | `#MAX_MOVES` | 向 All 傳送 `#CENSORED` |
| `Abnormal { winner: Some(_) }` | `#ABNORMAL` | 附帶勝敗以 pair 傳送 |
| `Abnormal { winner: None }` | `#ABNORMAL` | 僅向 All 傳送 `#ABNORMAL` |

`result.rs::pair_win_lose` 統一處理傳送給「勝者、敗者、觀戰者」3 個對象的 2 行（原因 + 勝敗）組裝邏輯。

## 9. 本儲存庫專屬擴充

在相容於 CSA v1.2.1 標準的用戶端可忽略未知鍵／未知行的前提下，所有擴充皆以
**附加行／附加區塊** 的形式，置於不會破壞標準流程的位置。

### 9.1 重新連線 (Reconnect_Token / `BEGIN Reconnect_State`) `**`

對局進行中若其中一方對局者斷線，只要在 `RECONNECT_GRACE_SECONDS` 所設定的 grace 期間
內重新登入，即可接續對局。

**1. 起點：對局開始時於 Game_Summary 結尾嵌入擴充行**

`summary.rs::GameSummaryBuilder::build_for` 僅在 `black_reconnect_token` /
`white_reconnect_token` 為 `Some` 時，於 `END Position` 之後、
`END Game_Summary` 之前輸出以下內容。由於是附加於標準項目之後，相容於 CSA v1.2.1
的用戶端可直接忽略：

```
Reconnect_Token:<32 hex>
```

`<32 hex>` 為由 `[0-9a-f]` 組成的固定 32 個字元（128 bit 亂數的小寫 hex 表示法）。
`crates/rshogi-csa-server/src/types.rs::ReconnectToken::generate` 會透過 `rand::random()`
將 16 byte 展開為 32 hex。用戶端不得截斷此值，必須保留原文儲存並
傳送。

**2. 用戶端重新登入**

斷線的用戶端透過新的 TCP 工作階段傳送以下內容：

```
LOGIN <handle>+<game_name>+<color> <password> reconnect:<game_id>+<token>
```

`<handle>+<game_name>+<color>` 與一般 LOGIN 相同，會經由
`crates/rshogi-csa-server-tcp/src/server.rs::parse_handle` 解析，因此在重新連線
請求中也不可省略。若傳送 bare `<handle>`，即使附帶 `reconnect:` token，也會
以 `LOGIN:incorrect` 拒絕。與 `x1` 模式旗標互斥。`<game_id>` 為
在 Game_Summary 中由 `Game_ID:` 收到的值，`<token>` 則為由 `Reconnect_Token:` 所
收到的 32 個字元。

**3. 伺服器端的判定與回應**

TCP 端由 `crates/rshogi-csa-server-tcp/src/server.rs::handle_reconnect_request`、
Workers 端由 `crates/rshogi-csa-server-workers/src/game_room.rs::GameRoom::handle_reconnect_request`
搜尋處於 grace 期間的對局，僅在 handle / color / token 全部相符時才
予以受理。

| 判定 | 回應 |
|---|---|
| token 相符 | TCP 端依序進行 transport handoff → 對局擁有者確認期限 → `LOGIN:<echo> OK` → 最新 resume message。Workers 端則為 `LOGIN:<echo> OK` → resume message。TCP 採用 bare handle（與 §4 相同），Workers 採用 `<handle>+<game_name>+<color>` 格式，但**顏色 token 會經 `color_to_str` 正規化**（`black` / `white`），因此即使重新連線時在 LOGIN 行傳送 `b` / `sente` 等 alias，伺服器仍會回傳 `black`。新的 LOGIN 路徑（§4）會將 raw 輸入原樣 echo 回傳，請注意僅此處行為不同 |
| game_id 不存在 / handle 或 color 不符 / token 不符 | `LOGIN:incorrect reconnect_rejected`（為防止 side-channel 資訊外洩，將各種原因整合為同一種回應） |
| 已透過其他路徑完成重新連線 | `LOGIN:incorrect reconnect_already_resumed` |
| game loop 端已超過 deadline | `LOGIN:incorrect reconnect_aborted` |

**4. resume message 的格式**

`server.rs::build_resume_message`（TCP）與 `crates/rshogi-csa-server-workers/src/reconnect.rs::build_resume_message`
（Workers）會將以下內容作為單一 multi-line 訊息送出：

```
BEGIN Game_Summary
... (受理重新連線當下的 position_section，包含 Reconnect_Token: 擴充行)
END Game_Summary
BEGIN Reconnect_State
Current_Turn:<+|->
Black_Time_Remaining_Ms:<u64>
White_Time_Remaining_Ms:<u64>
Current_Turn_Remaining_Ms:<u64>
Last_Move:<csa-move>      ← 僅在有前一手棋步時出現
END Reconnect_State
```

`BEGIN Reconnect_State` ... `END Reconnect_State` 為本儲存庫專屬擴充，CSA 標準中並
不存在。

`Black/White_Time_Remaining_Ms` 為已確定下棋後的基本時間餘額，不扣除目前這一手已經過的時間。
在 Fischer 計時規則下，代表伺服器已加上加秒後的 slot。
`Current_Turn_Remaining_Ms` 為傳送當下目前這一手的剩餘可用時間，已納入讀秒、加秒、
計時捨入與重新連線補償並扣除經過時間，但不包含通訊緩衝時間。
TCP 會依據目前這一手的固定期限於傳送前即時計算；Workers 則不沿用已儲存 snapshot 中的舊計時資料，
而是從套用補償後的 core 重新計算。

client 會將此擴充值扣除接收後的經過時間與通訊緩衝時間，作為暫時性的搜尋上限
使用。此值不會重複從基本時間餘額中扣除，並在收到目前這一手的棋步廣播後解除該上限。
每次重新連線皆會以新值覆寫，因此即使多次重新連線也不會重複扣除。
舊版用戶端可將此視為未知擴充行而忽略，但若要避免高估剩餘時間，仍需更新 client。
若舊版 server 未傳送此行，新版 client 會繼續沿用原有的基本時間餘額來計算。
由於此值無法包含傳送到接收之間的延遲，因此仍須預留通訊緩衝時間。

TCP 的重新連線寬限期間不會暫停計時器。仍在線的對手所下的棋步與認輸，以及計時到期時的超時判負，在寬限期間仍會
照常處理，且等待重新連線的時間不會計入棋步的消耗時間。重新連線的成功回應與狀態重傳由
負責驅動對局的任務執行，並回傳已反映寬限期間內棋步的棋盤局面、最後一手與目前輪到誰下。
計時期限與寬限期限以先到期者為準，若同時到期則優先判定為超時判負。
當期限到期與重新連線發生競合時以期限優先，終局後即不再受理重新連線。
重傳失敗時會關閉該連線，僅在原本的寬限期限內接受重試。
即使雙方皆斷線，也不會延長原本的寬限期限與計時期限。

### 9.2 Lobby 配對 (`MATCHED <room_id> <color>`) `**`

Workers 限定的專屬路徑。採用獨立於 CSA 標準 LOGIN 之外的路徑（`/ws/lobby` route），
由 2 個 client 各自傳送 `LOGIN_LOBBY <handle>+<game_name>+<color> <password>`
進行配對 → 核發 `room_id` → 通知 `MATCHED <room_id> <color>` → 連線至一般的
GameRoom DO，依此流程進行。

| 行 | 作用 | 產生／受理位置 |
|---|---|---|
| `LOGIN_LOBBY <handle>+<game_name>+<color> <password>` | 加入 queue | [`crates/rshogi-csa-server-workers/src/lobby_protocol.rs`](../../crates/rshogi-csa-server-workers/src/lobby_protocol.rs) 的 `parse_login_lobby` |
| `LOGOUT_LOBBY` | 離開 queue | [`crates/rshogi-csa-server-workers/src/lobby.rs`](../../crates/rshogi-csa-server-workers/src/lobby.rs) 的 `LobbyDO::handle_queued_line`（`LOGOUT_LOBBY` arm） |
| `LOBBY_PONG` | client → server。更新公開 queue 中該用戶端最後一次確認仍在線的時間戳記，即使從休眠恢復後也能維持 TTL。由 client 定期傳送（伺服器不會傳送 `LOBBY_PING`） | `lobby.rs::Lobby::handle_queued_line`（`LOBBY_PONG` arm） |
| `LOGIN_LOBBY:<handle> OK` | queue 登錄成功 | `lobby_protocol.rs::build_login_ok_line` |
| `LOGIN_LOBBY:incorrect <reason>` | 登錄失敗（`reason` 請參閱 `lobby_protocol.rs::LoginLobbyError::reason`） | `lobby_protocol.rs::build_login_incorrect_line` |
| `MATCHED <room_id> <color>` | 配對成立。`<room_id>` 為 `lobby-<game_name>-<32hex>`（`lobby_protocol.rs::build_room_id`） | `lobby_protocol.rs::build_matched_line` |

詳細設計請參閱 [`lobby_design.md`](lobby_design.md)，維運 runbook 請參閱
[`lobby_e2e_runbook.md`](lobby_e2e_runbook.md)。

### 9.2.1 Workers 的私人對局

僅可在 `PRIVATE_CHALLENGE_ENABLED=true` 的環境中使用，預設為停用。
邀請者在 `/ws/lobby` 傳送以下指令，並將回傳的 token 分享給對手。
`<clock_preset>` 須指定維運端已登錄於 `CLOCK_PRESETS` 中的名稱。

```text
CHALLENGE_LOBBY alice bob black <clock_preset>
CHALLENGE_LOBBY:OK <token> 3600
```

希望的先後手可指定為 `black` / `white` / `free`。末尾可指定起始局面的 SFEN，
省略時為無讓子的初始局面。計時規則與起始局面會在發出邀請時固定，不會使用 Buoy 的局面或剩餘次數。
回應結尾為有效期間秒數（`CHALLENGE_TTL_SEC`，預設 3600）。

雙方各自透過自己的 Lobby 連線傳送以下內容。private 的 Lobby LOGIN 僅受理 `free`。

```text
LOGIN_LOBBY alice+private-<token>+free <password>
LOGIN_LOBBY:alice OK
```

雙方皆完成 LOGIN 後，雙方都會收到 `MATCHED <room_id> <color>`，並關閉 Lobby 連線。
`<room_id>` 是由 token 雜湊值產生的識別碼。雙方接著連線至 `/ws/<room_id>`，
並以通知中分配到的先後手進行一般 LOGIN，例如 `LOGIN alice+private-<token>+black <password>`。
待對手也完成 LOGIN 後便會收到 Game_Summary，並如同一般對局由雙方送出 `AGREE` 開始。
GameRoom 僅受理受邀 handle、分配到的先後手與 token 相符的組合。
token 不會保存於 Game_Summary 中，也不會保存於棋譜或公開索引的對局名稱中。

- 系統會拒絕邀請自己、非受邀的 handle，以及已過期或已消耗的 token。
- 等待期間若斷線，可在有效期間內以相同 token 重新連線。若在連線仍維持時
  以相同 handle 重複 LOGIN，會以 `already_logged_in` 拒絕。
- `match_start_failed` 表示 GameRoom 準備失敗。雙方的等待連線皆會關閉，
  請雙方使用同一組 token 從 Lobby 重新連線。
- token 僅於配對成立時消耗一次。`match_cancelled` 表示配對成立處理失敗。
  token 消耗後若啟動或通知失敗，系統會嘗試取消房間，因此
  請重新發出新的邀請。發生內部通訊異常時，不保證取消作業一定能完成。即使已收到 `MATCHED` 但對手未抵達，請關閉連線，
  與對手確認後以新的邀請重來。系統不保證通知與網路傳遞的原子性。
- 配對成立後，除邀請的剩餘時間外，另有 60 秒的加入寬限期。雙方須於此期間內向 GameRoom
  執行 LOGIN。此期限不適用於已開始對局的接續，也不適用於已設定的重新連線寬限期。
- 以 `private-` 開頭的房間名稱與對局名稱保留供私人對局專用，若作為一般對局直接進行 LOGIN 將會被拒絕。
- 未消耗的邀請數上限為 `LOBBY_QUEUE_SIZE_LIMIT`（預設 100）。達到上限時
  會回傳 `CHALLENGE_LOBBY:incorrect queue_full`。

handle 的身分驗證與一般 LOGIN 相同，取決於 `WORKERS_HANDLE_AUTH`。
未設定於 whitelist 的 handle 屬於自行申報，私人對局本身不會額外強化身分驗證。
請勿公開 token 與連線資訊。私人對局僅用於限制參與者，並不代表會將棋譜或觀戰設為
不公開。公開範圍請另行於 [存取控制](viewer_access_control.md) 設定。
TCP 的 `%%CHALLENGE` 與 Workers 的 Lobby 指令為不同路徑。

### 9.3 Floodgate opt-in gate

opt-in flag（`--allow-floodgate-features` / 環境變數）所控管的並非 **指令本身**，
而是 **啟動時的組態啟用（等級分的持久儲存 / history / scheduler / 確定斷線判負等）**。

具體行為如下：

- `%%FLOODGATE rating <handle>` 一律受理，並直接回傳 `rate_storage.load()` 的結果
  （TCP `server.rs` 的 `FloodgateRating` arm）。若未接入等級分的持久儲存，
  則會改為回傳 `NOT_FOUND` 回應。
- `%%FLOODGATE history [N]` 亦一律受理（TCP `server.rs` 的 `FloodgateHistory`
  arm）。若 `history_storage` 未接線，則回傳 `##[FLOODGATE] history ERROR not_configured`。
- 若在要求需要 opt-in 的組態（例如啟用 `JsonlFloodgateHistoryStorage`、啟動排程器、
  確定斷線判負等）的情況下，仍以 `allow_floodgate_features=false`
  啟動，TCP `server.rs::prepare_runtime` 會回傳 `Err` 並終止行程。

受 opt-in flag 控管的欄位集合（`FloodgateFeatureIntent`）與驗證
邏輯（`validate_floodgate_feature_gate`）的單一事實來源位於 core crate 的
[`crates/rshogi-csa-server/src/config.rs`](../../crates/rshogi-csa-server/src/config.rs)。各個 frontend 將「組態 → 需求集合
（intent）」推導出的路徑各有不同：TCP 集中於 `crates/rshogi-csa-server-tcp/src/server.rs::floodgate_intent_from_config`
一處，Workers 則是在解析環境變數時以 inline 方式組裝 `FloodgateFeatureIntent`
（`crates/rshogi-csa-server-workers/src/game_room.rs::resolve_reconnect_grace`
/ `resolve_floodgate_history_storage`、[`crates/rshogi-csa-server-workers/src/games_index.rs`](../../crates/rshogi-csa-server-workers/src/games_index.rs)）。

### 9.4 Clock 擴充 (`Time_Unit:1msec` / `countdown_msec`) `**`

本儲存庫專屬擴充的 clock variant `countdown_msec` 會在 `Game_Summary` 中輸出
`Time_Unit:1msec`。這是原版 Floodgate 所沒有、以 1ms 為精度的讀秒
單位，專為在 staging 環境執行短時間 E2E（例如 10s + 100ms）而導入。
production 環境預設使用與原版 Floodgate 相容的 `countdown`（`Time_Unit:1sec`），
不會輸出 `Time_Unit:1msec`。

實作位置：`crates/rshogi-csa-server/src/game/clock.rs::MillisecondsCountdownClock::format_summary`。
詳細維運方式與各環境差異請參閱 [`clock_defaults.md`](clock_defaults.md)。

下棋通知與觀戰 snapshot 的 `T<units>` 會遵循 `Time_Unit`
（`countdown` / `fischer` 為秒、`countdown_msec` 為毫秒、`stopwatch` 為分鐘）。
由於 [CSA 標準棋譜格式 V2.2](https://www.computer-shogi.org/protocol/record_v22.html) 的消耗時間固定以秒為單位，儲存的棋譜中 `T` 會轉換為秒。通訊用的 `Time_Unit` 不會改變棋譜的時間單位。例如毫秒計時的通知 `T1250` 在
棋譜中會記錄為 `T1`，分鐘計時的通知 `T2` 在棋譜中會記錄為 `T120`。

## 10. 相關文件

實作位置與維運資訊不在本文件的涵蓋範圍內。請參閱以下文件：

- [`README.md`](README.md) - 本目錄的索引
- [`deployment.md`](deployment.md) - Cloudflare Workers 的建置 / 維運 runbook
- [`lobby_design.md`](lobby_design.md) - LobbyDO 的詳細設計
- [`lobby_e2e_runbook.md`](lobby_e2e_runbook.md) - Lobby 配對的實機 E2E 維運
- `.claude/skills/csa-e2e/SKILL.md` - Workers deploy 環境下的實機對局情境集
- [`viewer_access_control.md`](viewer_access_control.md) - viewer / spectate API 的 access control 維運
- [`../csa-client.md`](../csa-client.zh-TW.md) - CSA client (`csa_client`) 的使用方式

Workers 的毫秒計時器會在儲存的棋譜中，為每一手加上 `'RSHOGI_TIME_MS:<ms>` 註解，以保留重新連線補償後的消耗時間。終局後的觀戰 snapshot 會依據此值還原毫秒精度。標準的 `T` 行仍維持以秒為單位，沒有註解的既有棋譜則以秒精度還原。

### 先後手各自的計時器

在實際總基本時間不同的對局中，會改為傳送 `BEGIN Time+` / `END Time+` 與 `BEGIN Time-` / `END Time-`，取代共用的 `BEGIN Time`。各區塊內會依相同順序包含 `Time_Unit`、`Total_Time`、`Byoyomi` 或 `Increment`，以及 `Least_Time_Per_Move`。若雙方計時器設定相同，則使用既有的共用區塊。指定方式請參閱 [計時器設定](clock_defaults.md#先後別の総持ち時間)。
