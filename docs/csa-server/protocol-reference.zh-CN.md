<!-- i18n-source: 599f3b5fa27e7f652e82db6697f1dbc31e36bc22 -->
[日本語](protocol-reference.md) | [English](protocol-reference.en.md) | **简体中文** | [繁體中文](protocol-reference.zh-TW.md)

# rshogi-csa-server 协议参考

本文档面向用户，介绍 `rshogi-csa-server`（TCP / Cloudflare Workers 共用的 core crate）及其上层的 `rshogi-csa-server-tcp` / `rshogi-csa-server-workers` 所使用的 CSA 协议方言。旨在让 OSS 用户结合实现位置（文件 + symbol 名称），一目了然地了解“从 CSA client 连接到 rshogi-oss 时，可以发送什么以及会返回什么”。

实现位置使用 **symbol 名称而非行号**（`file::function` / `file::Type::method` / `file::module`）表示。由于行号会随代码修改而失效，因此不标注行号。如需根据 symbol 名称查找对应行，请使用 `rg "fn parse_command\("` 等命令 grep 查找。

`*` 标记表示本仓库自定义扩展，`**` 标记表示本仓库自定义扩展中有意偏离 CSA v1.2.1 标准兼容范围的部分（为兼容 Floodgate 系列而添加）。

## 1. 本文档的范围

| 包含 | 不包含 |
|---|---|
| 标准 CSA 命令（LOGIN / AGREE / Move / TORYO / KACHI / CHUDAN）在本仓库中的接受范围 | 协议设计的会议纪要与历史沿革 |
| x1 扩展命令（`%%WHO` 至 `%%FLOODGATE rating`）及响应 framing | 具体运维环境的参数与 URL |
| 本仓库自定义扩展（`Reconnect_Token` / `BEGIN Reconnect_State` / Lobby `MATCHED`） | Floodgate opt-in gate 的运维方式（另见其他文档） |
| 各命令的实现位置（文件 + symbol 名称） | TCP / Workers 的部署步骤（另见其他文档） |

CSA 协议的通用规范以及原版 Floodgate 的运维详见 §2 的外部参考；本文档以契约的形式，说明“本仓库实现所接受和返回的协议词汇”。

## 2. 外部规范参考

本仓库的实现基于以下公开规范 / 兼容实现。在解读标准命令时，对于本仓库未记录的细节（例如 `T<units>` 的表示方式或 `Game_Summary` 的必填键顺序），请参考这些第一手资料。

| 类别 | 名称 | 主要用途 |
|---|---|---|
| 公开规范 | CSA 通信协议（[`computer-shogi.org/protocol`](http://www2.computer-shogi.org/protocol/)） | LOGIN / Game_Summary / 着法 token 的原始规范 |
| 兼容实现 | Ruby [shogi-server](https://github.com/TadaoYamaoka/shogi-server) | x1 扩展（`%%WHO` 等）以及等效于 Floodgate 的匹配实现的行为参考 |
| 兼容运维 | Floodgate（`wdoor.c.u-tokyo.ac.jp`） | 用于连接验证的代表性公开服务器。本仓库虽为独立服务器实现，但 `%%FLOODGATE history` / `%%FLOODGATE rating` / Lobby 匹配均沿用其运维惯例 |

## 3. wire format 概览

- 基于行，1 条消息 = 1 行。接收端同时兼容 CR/LF。发送端的行尾换行符因 frontend 而异：
  - **TCP**：附加 CRLF（`\r\n`）（[`crates/rshogi-csa-server-tcp/src/transport.rs`](../../crates/rshogi-csa-server-tcp/src/transport.rs) 中的 `TcpTransport::send_line`）。
  - **Workers**：仅附加 LF（`\n`）（`crates/rshogi-csa-server-workers/src/game_room.rs::send_line`、`crates/rshogi-csa-server-workers/src/lobby.rs::send_line` 的薄封装）。
- 单行解析由 [`crates/rshogi-csa-server/src/protocol/command.rs`](../../crates/rshogi-csa-server/src/protocol/command.rs) 中的 `parse_command` 负责，客户端发送端的组装由同一文件中的 `serialize_client_command` 负责。两者通过测试保证了所有主要变体均满足 roundtrip 性质 `parse_command(serialize(c)) == c`（`command.rs::tests::parse_then_serialize_then_parse_is_stable_for_all_variants`）。
- 空行（仅换行符）表示 keep-alive（`ClientCommand::KeepAlive`）。
- 服务器 → 客户端方向的响应同时存在两种形式：CSA 标准响应（例如 `LOGIN:alice OK` / `START:<game_id>`）以及 x1 扩展引入的 `##[<TAG>] ... ##[<TAG>] END`。`##` 前缀为本仓库扩展，`#` 前缀（`#WIN` 等）为 CSA 标准终局代码。

## 4. 标准 CSA 命令（client → server）

全部由 `command.rs::parse_command` 接受。

| 输入行 | 是否接受 | 备注 |
|---|---|---|
| `LOGIN <name> <password>` | ✅ | 以常规模式加入对局。密码存储兼容 shogi-server（[`crates/rshogi-csa-server-tcp/src/auth.rs`](../../crates/rshogi-csa-server-tcp/src/auth.rs)） |
| `LOGIN <name> <password> x1` | ✅ | 请求 x1 扩展模式（`command.rs::parse_command` 内的 x1 token 分支）。在 **TCP** 中，仅设置了该标志的会话才会接受 `%%WHO` / `%%LIST` 等 global query 类命令（TCP `server.rs::run_waiter`）。**Workers** 既不保存也不引用 `x1` 标志，因此无论是否带有该标志，均未接入 global query 类命令（详见 §5） |
| `LOGIN <name> <password> reconnect:<game_id>+<token>` `**` | ✅ | 重新连接路径（§9.1）。与 `x1` 互斥（位于 `parse_command` 的同一分支中） |
| `LOGOUT` | ✅ | 若包含多余 token 则拒绝 |
| `AGREE [<game_id>]` | ✅ | 省略 `<game_id>` 时为 `None` |
| `REJECT [<game_id>]` | ✅ | 同上 |
| `<sign><from><to><PT>[,T<units>][,'<comment>]` | ✅ | 着法。通过开头的 `+`/`-` 判断先手或后手。`'<comment>` 为 Floodgate 扩展注释（PV 等）。**为兼容 CSA 会接受 `T<units>`，但不会计入服务器时钟**：实际耗时由 `crates/rshogi-csa-server/src/game/room.rs::GameRoom::handle_move` 根据服务器端的 `now_ms - move_started_at` 计算。`command.rs::parse_move` 仅提取 `<token>` 和 `'<comment>` |
| `%TORYO` / `%KACHI` / `%CHUDAN` | ✅ | 认输 / 入玉宣言 / 中断 |
| 空行 | ✅ | keep-alive（`ClientCommand::KeepAlive`） |

服务器 → 客户端方向的标准响应及其在本仓库中的实现位置（以函数 / 类型名称表示）：

| 响应 | 含义 | 生成位置 |
|---|---|---|
| `LOGIN:<echo> OK` | 认证成功（加入新对局路径）。`<echo>` 在 **TCP 中为 bare `<handle>`**（`crates/rshogi-csa-server-tcp/src/server.rs::handle_connection` 中发送 LOGIN 成功响应处），在 **Workers 中则将 LOGIN 行收到的 `<handle>+<game_name>+<color>` 按 raw 输入原样 echo**（由 `crates/rshogi-csa-server-workers/src/game_room.rs::GameRoom::handle_login` 调用 [`crates/rshogi-csa-server-workers/src/session_state.rs`](../../crates/rshogi-csa-server-workers/src/session_state.rs) 中的 `LoginReply::Ok::to_line`）。重新连接路径的 echo 规则请参见 §9.1（仅 Workers 会对颜色 token 进行规范化） | TCP `server.rs::handle_connection` / Workers `session_state.rs::LoginReply` |
| `LOGIN:incorrect [<reason>]` | 认证失败。`<reason>` 为本仓库扩展，返回 `unknown_game_name` / `already_logged_in` / `rate_limited retry_after=<sec>` / `reconnect_rejected` / `reconnect_already_resumed` / `reconnect_aborted` / `handle_auth_failed` `*`（`handle_auth_failed` **仅限 Workers**，当 `WORKERS_HANDLE_AUTH` whitelist [#664](https://github.com/SH11235/rshogi/issues/664) 中已注册 handle 的 password SHA256 不匹配，或因环境变量中的 JSON 配置无效而触发 fail-closed 全部拒绝时返回。TCP 端不返回此 reason） | TCP `server.rs::handle_connection` 的各拒绝路径（handle 解析失败 / `parse_handle` 失败 / `clock_presets` 不匹配）以及重新连接路径 `server.rs::handle_reconnect_request`；Workers `game_room.rs::enforce_handle_auth` / `lobby.rs::enforce_lobby_handle_auth`（`handle_auth_failed`） |
| `START:<game_id>` | 双方 AGREE 后的对局开始通知 | `crates/rshogi-csa-server/src/game/room.rs::GameRoom::handle_agree` |
| `REJECT:<game_id>` | 任一方发送了 REJECT | TCP `server.rs::drive_game_inner` 中 AGREE 结果为 false 的路径（根据 `server.rs::wait_both_agree` 的返回值进行分支） |
| `<token>,T<units>` | 1 手着法的 broadcast（发送给各 client / 观战者）。`T<units>` 为服务器端 `room.rs` 计算出的耗时按 `Game_Summary` 中的 `Time_Unit` 单位向下取整后的值 | `room.rs::GameRoom::handle_move`（生成 broadcast 行）、TCP `server.rs::parse_move_broadcast`（接收端辅助函数） |
| `##[CLOCK] {"black_remaining_ms":<ms>,"white_remaining_ms":<ms>,"side_to_move":"sente"\|"gote","ply":<n>}` `*` | **仅限 Workers 观战者**。在每个推进棋盘局面的 `<token>,T<units>` 之后（若附带 `'<comment>` 行则紧随该行之后，否则紧随该着法行之后），发送服务器时钟的剩余基本用时（ms）与下一行棋方。`ply` 与该着法的值相同。viewer 每手都会使用该值重新同步本地倒计时（countdown）的锚点（anchor），以防止因 `T<units>` 不足一单位部分的向下取整或通信延迟导致误差累积。现有 client 可将其作为未知的 `##[...]` 行忽略。不发送给对局者及 TCP frontend | Workers `game_room.rs::GameRoom::dispatch_broadcasts` / `spectator_snapshot.rs::build_spectator_clock_update` |
| `'<comment>` | **仅限观战者**的附带行。将紧邻其前的 `<token>,T<units>` 所附带的 Floodgate 评估值注释（`* <eval> <pv...>` 等）以单行形式仅推送给除对局者之外的观战者（`BroadcastTarget::Spectators`）。不发送给对局者是为了防止引擎的分析信息泄露给对手。与着法行在同一 ply 发送，现有 viewer client 可兼容并忽略以 `'` 开头的行。若着法没有注释，则不会输出该行 | `room.rs::GameRoom::apply_move`（着法带有 comment 时添加）、Workers `game_room.rs::dispatch_broadcasts`→`send_to_spectators` / TCP `server.rs::dispatch`（均为 Spectators 路径） |

## 5. x1 扩展命令列表

CSA 标准之外的 `%%` 系列扩展命令。受理条件因 frontend 而异：

- **TCP**：仅对成功建立 `LOGIN ... x1` 的会话受理。对于非 x1 的 waiter，`crates/rshogi-csa-server-tcp/src/server.rs::run_waiter` 收到 `%%` 系列输入后会按断开连接处理。
- **Workers**：不保存也不检查 `x1` 标志，而是由 `crates/rshogi-csa-server-workers/src/game_room.rs` 中的 `GameRoom::handle_player_control_command` / `GameRoom::handle_spectator_line` 路径直接处理 `parse_command` 的结果。即使客户端未发送 `LOGIN ... x1`，也可以使用下表中 Workers 支持的命令。

响应的 framing 规则在各 frontend 间通用，**除 `%%VERSION` 外**的所有响应均遵循 §6 的 `##[<TAG>] ... ##[<TAG>] END` 约定。唯有 `%%VERSION` 为单行响应（`##[VERSION] <impl> <ver>`），没有 `END` 终止行（`info.rs::version_lines` 仅返回 1 行），因此客户端读取 `%%VERSION` 的响应时，读完单行即可结束。

具体实现上，命令解析位于 `command.rs::parse_x1`，响应行生成则分布在 [`crates/rshogi-csa-server/src/protocol/info.rs`](../../crates/rshogi-csa-server/src/protocol/info.rs) 以及各 frontend 的会话循环（[`crates/rshogi-csa-server-tcp/src/server.rs`](../../crates/rshogi-csa-server-tcp/src/server.rs)、[`crates/rshogi-csa-server-workers/src/game_room.rs`](../../crates/rshogi-csa-server-workers/src/game_room.rs)）中。

**frontend 支持情况**：x1 命令的解析本身集中在 core crate（即上述 `parse_x1`），但**实际响应哪些命令由各 frontend 独立决定**。由于 Workers 采用的是作用域限定在单个对局房间的 DO 架构，因此未接入 global query 系列命令（`%%WHO` / `%%LIST` / `%%SHOW` / `%%VERSION` / `%%HELP` / `%%FLOODGATE ...`）。

| 命令 | 说明 | TCP | Workers | 响应行生成 |
|---|---|---|---|---|
| `%%WHO` | 已登录玩家列表。按 name 升序输出 `##[WHO] <name> <status>`，以 `##[WHO] END` 终止 | ✅ | ❌ | `info.rs::who_lines` |
| `%%LIST` | 活跃对局列表。输出 `##[LIST] <game_id> <black> <white> <game_name> <started_at>` + END | ✅ | ❌ | `info.rs::list_lines` |
| `%%SHOW <game_id>` | 单个对局的摘要。未注册时返回 `##[SHOW] NOT_FOUND <game_id>`，后接 END | ✅ | ❌ | `info.rs::show_lines` |
| `%%MONITOR2ON <game_id>` | 订阅观战（开始接收 broadcast）。响应为 `##[MONITOR2] BEGIN <id>`；不存在时返回 `##[MONITOR2] NOT_FOUND <game_id>`；重复订阅时返回 `##[MONITOR2] BUSY <game_id>`。`<id>` 在 **TCP 中为请求的 `<game_id>`**，在 **Workers 中为 `monitor_id`（若有 active_game_id 则取该值，否则取 `room_id`）**。**Workers 的 snapshot 正文**（`BEGIN` 至 `END` 之间）在 Game_Summary 块之后按 `<token>,T<units>` 格式输出每步着法（`T<units>` 由 `at_ms` 差值重新计算）；若该着法带有注释，则紧接其后追加 1 行 `'<comment>`（与实时 broadcast 中的观战者专用注释行格式一致）。若 DO 已终局，还会在末尾附加结果代码行（如 `#RESIGN` 等） | ✅ | ✅ (spectator 路径) | TCP `server.rs` 的 `ClientCommand::Monitor2On` arm / Workers `game_room.rs::GameRoom::handle_spectator_line` 的 `Monitor2On` arm，snapshot 正文由 `spectator_snapshot.rs::build_spectator_snapshot` 生成 |
| `%%MONITOR2OFF <game_id>` | 取消观战订阅。响应为 `##[MONITOR2OFF] <id>` + END（`<id>` 的规则与 §MONITOR2ON 相同：TCP 为 `<game_id>`，Workers 为 `monitor_id`）。在 Workers 中，若传入未注册的 `<game_id>`，存在返回 `##[MONITOR2OFF] NOT_FOUND <requested>` + END 的处理路径 | ✅ | ✅ (spectator 路径) | TCP `server.rs` 的 `Monitor2Off` arm / Workers `game_room.rs::GameRoom::handle_spectator_line` 的 `Monitor2Off` arm |
| `%%CHAT <message>` | 向房间内广播聊天消息。响应为 `##[CHAT] OK <game_id>`；未观战时返回 `##[CHAT] NOT_MONITORING`（broadcast 格式为 `##[CHAT] <handle>: <message>`） | ✅ | ✅ (player + spectator) | TCP `server.rs` 的 `Chat` arm / Workers `game_room.rs` 的 `Chat` arm（player + spectator 路径） |
| `%%VERSION` | 实现名称 + 版本号共 1 行。`##[VERSION] rshogi-csa-server <CARGO_PKG_VERSION>`。**与其他 x1 响应不同，不含 END 终止行**（§6 的例外） | ✅ | ❌ | `info.rs::version_lines` |
| `%%HELP` | 可受理的命令列表（统一遵循 `advertise == accept`） | ✅ | ❌ | `info.rs::help_lines` |
| `%%SETBUOY <game_name> <moves...> <count>` | 注册 Buoy。**必须具备 admin 权限**：TCP 通过精确匹配 `config.admin_handles` 中的 handle 进行判定，Workers 需在同一 session 内先通过 `%%ADMIN <token>` 完成认证（[#621](https://github.com/SH11235/rshogi/issues/621)，[`admin_auth.md`](admin_auth.md)）。响应为 `##[SETBUOY] OK <buoy> <count>` / `PERMISSION_DENIED` / `ERROR <buoy> <reason>` | ✅ | ✅ (player 路径) | TCP `server.rs` 的 `SetBuoy` arm / Workers `game_room.rs::GameRoom::handle_player_control_command` 的 `SetBuoy` arm |
| `%%DELETEBUOY <game_name>` | 删除 Buoy。必须具备 admin 权限（Workers 必须先通过 `%%ADMIN <token>` 完成认证，[`admin_auth.md`](admin_auth.md)）。响应为 `##[DELETEBUOY] OK/PERMISSION_DENIED/ERROR` | ✅ | ✅ (player 路径) | TCP `server.rs` 的 `DeleteBuoy` arm / Workers `game_room.rs` 的 `DeleteBuoy` arm |
| `%%ADMIN <token>` `*` (仅 Workers) | 在同一 session 内提升为 admin 权限（[#621](https://github.com/SH11235/rshogi/issues/621)）。将 `token` 与 `ADMIN_API_TOKEN`（Cloudflare secret）进行 constant-time 比较，一致时返回 `##[ADMIN] OK`，其余情况（token 不一致 / secret 未配置 / 缺少 token 部分）一律返回 `##[ADMIN] PERMISSION_DENIED`（不泄露是否识别 admin command 以及是否已配置 secret）。session 关闭后权限失效。详见 [`admin_auth.md`](admin_auth.md) | ❌ (TCP 由 `admin_handles` 另行管理) | ✅ (player 路径) | Workers `admin_auth.rs::parse_admin_line` + `game_room.rs::handle_admin_elevation` |
| `%%GETBUOYCOUNT <game_name>` | 查询 Buoy 剩余数量。响应为 `##[GETBUOYCOUNT] <buoy> <n>` / `NOT_FOUND` / `ERROR` | ✅ | ✅ (player 路径) | TCP `server.rs` 的 `GetBuoyCount` arm / Workers `game_room.rs` 的 `GetBuoyCount` arm |
| `%%FORK <source_game> [<buoy_name>] [<nth_move>]` | 从历史对局派生 buoy。遵循“若第 2 个 token 为数字则解析为 `nth_move`”的歧义消解规则（参见 `command.rs::ClientCommand::Fork` 的 doc 注释） | ✅ | ✅ (player 路径) | TCP `server.rs` 的 `Fork` arm / Workers `game_room.rs` 的 `Fork` arm |
| `%%FLOODGATE history [N]` `*` | 最近 N 局 Floodgate 对局记录。省略 `limit` 时由 frontend 默认补全为 10 局 | ✅ | ❌ | `info.rs::floodgate_history_lines` |
| `%%FLOODGATE rating <handle>` `*` | 单个玩家的 rate / wins / losses / last_game_id / last_modified | ✅ | ❌ | `info.rs::floodgate_rating_lines` |

TCP 的 `%%CHAT` 最多受理 64 KiB（包含带 handle 名称的广播行及末尾 CR）。
判定条件为按 UTF-8 字节数计算满足 `message.len() + handle.len() + 12 <= 65536`。
超出上限时，向发送者返回 `##[CHAT] TOO_LONG` 和 `##[CHAT] END`，既不截断正文，也不进行广播。
发送者及其他观战者的连接均保持不断开。此上限适用于 TCP frontend。

`%%HELP` 按照 `advertise == accept` 原则实现，`%%HELP` 的单行摘要与本表列出的命令始终保持一致（`info.rs::help_lines` 中的列表与 `command.rs::parse_x1` 的 `match` 分支通过 `info.rs::tests::help_lines_cover_currently_wired_commands` 进行关联校验）。此外，由于仅 TCP frontend 响应 `%%HELP`，在 Workers 中切勿将 `info::help_lines` 的 advertise list 直接视作 wire 约定。

## 6. 服务器响应 framing

x1 扩展命令响应通用的 framing 规范如下：

- 响应由 1 行及以上正文与终止行组成。
- 即使正文为空（例如没有观战中的对局，`%%LIST` 返回 0 条），也必然会输出终止行。
- 每个响应都有一个 **framing key**，终止行格式为“framing key + ASCII 空格 + `END`”。framing key 通常为 `##[<TAG>]`，唯独 `%%FLOODGATE` 系列带有固定后缀词（`history` / `rating`），由 `##[FLOODGATE] history` / `##[FLOODGATE] rating` 整体作为 framing key 使用。

| 命令 | framing key | 终止行 |
|---|---|---|
| `%%WHO` / `%%LIST` / `%%SHOW` / `%%HELP` 等 | `##[<TAG>]` | `##[<TAG>] END` |
| `%%MONITOR2ON`（响应 tag 为 `MONITOR2`） | `##[MONITOR2]` | `##[MONITOR2] END` |
| `%%MONITOR2OFF` | `##[MONITOR2OFF]` | `##[MONITOR2OFF] END` |
| `%%FLOODGATE history [N]` | `##[FLOODGATE] history` | `##[FLOODGATE] history END` |
| `%%FLOODGATE rating <handle>` | `##[FLOODGATE] rating` | `##[FLOODGATE] rating END` |

`<TAG>`（即 `##[ ... ]` 中的内容）仅由 ASCII 大写字母、数字和 `_` 组成。通过约定字段值中不包含 ASCII 空白字符（例如 `FloodgateHistoryEntry` 的各字段），并配合 `info.rs::floodgate_history_lines` / `info.rs::floodgate_rating_lines` 中的 `debug_assert!`，确保行 framing 不会被破坏。

**例外**：唯有 `%%VERSION` 为单行响应（`##[VERSION] <impl> <ver>`），没有终止行（`info.rs::version_lines` 仅返回 1 行）。这是因为它仅是以 1 行返回 Cargo.toml 版本号的轻量级查询，不具备字段结构，因此省略了 framing。客户端读取 `%%VERSION` 的响应时读完单行即可结束，对其余 x1 命令则读取至上述 framing key 对应的终止行，即可安全切分多行响应。

其他 `##` 前缀响应（上表之外的运维通知类）：

| 响应 | 用途 | 生成位置 |
|---|---|---|
| `##[NOTICE] server shutting down` `*` | TCP 服务器 graceful shutdown 通知 | TCP `server.rs` 的 shutdown 路径 |
| `##[NOTICE] session evicted by duplicate login` `*` | 重复登录时发送给旧会话的通知 | TCP `server.rs` 的 duplicate login 路径 |
| `##[ERROR] buoy '<name>' exhausted` `*` | Buoy 剩余数量为 0 时拒绝启动 | TCP `server.rs` 的 buoy 启动路径 |
| `##[ERROR] scheduled match aborted: ...` `*` | 调度器导致的对局中止 | [`crates/rshogi-csa-server-tcp/src/scheduler.rs`](../../crates/rshogi-csa-server-tcp/src/scheduler.rs) |

## 7. Game_Summary 块

CSA v1.2.1 标准的 `BEGIN Game_Summary` / `END Game_Summary` 组装逻辑集中在 [`crates/rshogi-csa-server/src/protocol/summary.rs`](../../crates/rshogi-csa-server/src/protocol/summary.rs) 中。

| 函数 | 用途 |
|---|---|
| `summary.rs::GameSummaryBuilder::build_for(you)` | 发送给对局者（含 `Your_Turn:`） |
| `summary.rs::GameSummaryBuilder::build_for_spectator(black_ms, white_ms)` `*` | 发送给观战者。不输出 `Your_Turn:`，并在末尾追加 `Black_Time_Remaining_Ms:` / `White_Time_Remaining_Ms:` |
| `summary.rs::standard_initial_position_block` | 无让子的初始局面 `BEGIN Position` ... `END Position` |
| `summary.rs::position_section_from_sfen` | 根据任意 SFEN 生成 Position 块 |

`build_for` 按以下顺序输出 CSA v1.2.1 标准字段：`Protocol_Version` → `Protocol_Mode` → `Format` → `Declaration`（仅在 27点法下为 `Jishogi 1.1`）→ `Game_ID` → `Name+` → `Name-` → `Your_Turn` → `Rematch_On_Draw` → `To_Move` → `BEGIN Time` ... `END Time` → `BEGIN Position` ... `END Position` →（本仓库扩展）`Entering_King_Rule:` → `Reconnect_Token:` → `END Game_Summary`。该顺序由 `summary.rs::tests::build_for_includes_required_csa_fields_in_order` 固定。

`Entering_King_Rule:` 扩展行通过 USI token（`CSARule24` / `CSARule27` 等，`EnteringKingRule::to_usi`）声明用于 `%KACHI` 判定的入玉规则。由于 CSA 标准的 `Declaration:` 仅定义了 27点法的 token，为准确传达 24点法等规则，该行始终输出。csa_client 会解析该行（若该行不存在，则按 `Declaration:Jishogi 1.1` → 27点法处理），并在 config 未显式指定 `EnteringKingRule` 时，通过 `setoption` 将其注入到引擎中。

## 8. 终局消息

在包含起始局面的全部对局历史中，当盘面、双方持驹及行棋方均相同的局面第 4 次出现时，裁定为千日手。周期超过 16 手的情况同样适用。在跨越这 4 次出现的整个区间内，若一方的所有走棋均为将军，则判将军方犯规负，且在第 1/2 次循环时不终局；若中途将军中断，则按普通千日手处理。其成立条件与[日本将棋联盟对局规则 第8条、第10条第10项](https://www.shogi.or.jp/match/taikyoku_rules/)保持一致。

本服务器对普通千日手不进行重赛，而是按既有规范以 `#DRAW` 结束对局。在 cold start 时，通过起始 SFEN 并重放全部着法来恢复历史记录，因此仅恢复最终 SFEN 无法得出相同的裁定。不再沿用过去“连续将军 1 次循环即终局”以及“复用搜索用 16 手窗口”的做法。

终局消息由 [`crates/rshogi-csa-server/src/game/result.rs`](../../crates/rshogi-csa-server/src/game/result.rs) 生成，并严格遵循 **“(a) 终局原因代码 → (b) 胜负代码”** 的发送顺序。映射关系定义在 `result.rs::GameResult::server_messages` 中：

| `GameResult` 变体 | 终局原因行 | 发送给胜者 / 败者 / 观战者 |
|---|---|---|
| `Toryo` (`%TORYO`) | `#RESIGN` | 胜者 `#WIN` / 败者 `#LOSE` / 观战者 `#WIN` |
| `TimeUp` | `#TIME_UP` | 同上 |
| `IllegalMove` (Generic / Uchifuzume / IllegalKachi) | `#ILLEGAL_MOVE` | 同上 |
| `Kachi` (`%KACHI` 成立) | `#JISHOGI` | 同上 |
| `OuteSennichite` (连续将军造成的千日手) | `#OUTE_SENNICHITE` | 同上（将军方为败者） |
| `Sennichite` (普通千日手) | `#SENNICHITE` | 向 All 发送 `#DRAW` |
| `MaxMoves` | `#MAX_MOVES` | 向 All 发送 `#CENSORED` |
| `Abnormal { winner: Some(_) }` | `#ABNORMAL` | 附带胜负结果进行 pair 分发 |
| `Abnormal { winner: None }` | `#ABNORMAL` | 仅向 All 发送 `#ABNORMAL` |

`result.rs::pair_win_lose` 统一封装了面向“胜者、败者、观战者”这 3 类接收方的 2 行消息（原因 + 胜负）组装逻辑。

## 9. 本仓库专有扩展

基于兼容 CSA v1.2.1 标准的客户端能够忽略未知键 / 未知行的前提，所有扩展均以 **追加行 / 追加块** 的形式嵌入到不破坏标准流程的位置。

### 9.1 重新连接 (Reconnect_Token / `BEGIN Reconnect_State`) `**`

对局中若有一方对局者断线，可在配置项 `RECONNECT_GRACE_SECONDS` 设定的宽限期内重新登录并恢复对局。

**1. 起点：对局开始时在 Game_Summary 末尾嵌入扩展行**

`summary.rs::GameSummaryBuilder::build_for` 仅在 `black_reconnect_token` / `white_reconnect_token` 为 `Some` 时，在 `END Position` 之后、`END Game_Summary` 之前输出以下内容。由于追加在标准项之后，兼容 CSA v1.2.1 的客户端可将其忽略：

```
Reconnect_Token:<32 hex>
```

`<32 hex>` 为固定 32 个 `[0-9a-f]` 字符（128 位随机数的小写十六进制表示）。`crates/rshogi-csa-server/src/types.rs::ReconnectToken::generate` 通过 `rand::random()` 将 16 字节展开为 32 个十六进制字符。客户端不得截断该值，必须原样保存并发送。

**2. 客户端的重新登录**

断线方客户端通过新的 TCP 会话发送以下内容：

```
LOGIN <handle>+<game_name>+<color> <password> reconnect:<game_id>+<token>
```

由于 `<handle>+<game_name>+<color>` 会经过与常规 LOGIN 相同的 `crates/rshogi-csa-server-tcp/src/server.rs::parse_handle` 解析，因此在重新连接请求中也不可省略。若仅发送裸 `<handle>`（bare handle），即使附带了 `reconnect:` token 也会被以 `LOGIN:incorrect` 拒绝。与 `x1` 模式标志互斥。`<game_id>` 为从 Game_Summary 的 `Game_ID:` 中收到的值，`<token>` 为从 `Reconnect_Token:` 收到的 32 个字符。

**3. 服务器端的判定与响应**

TCP 由 `crates/rshogi-csa-server-tcp/src/server.rs::handle_reconnect_request`、Workers 由 `crates/rshogi-csa-server-workers/src/game_room.rs::GameRoom::handle_reconnect_request` 查找处于宽限期内的对局，仅当 handle / color / token 全部一致时才予以受理。

| 判定 | 响应 |
|---|---|
| token 一致 | TCP 执行连接移交（transport handoff）→ 对局所有者确认期限 → 返回 `LOGIN:<echo> OK` → 发送最新 resume message。Workers 返回 `LOGIN:<echo> OK` → resume message。TCP 为 bare handle（与 §4 相同），Workers 中为 `<handle>+<game_name>+<color>` 格式，但**颜色 token 会通过 `color_to_str` 规范化**（`black` / `white`），因此即使重新连接时在 LOGIN 行中发送了 `b` / `sente` 等别名，服务器响应仍会返回 `black`。请注意，新建 LOGIN 路径（§4）会原样回显原始输入，唯独此处行为不同 |
| game_id 不存在 / handle 或 color 不一致 / token 不一致 | `LOGIN:incorrect reconnect_rejected`（为防止侧信道（side-channel）信息泄露而合并了原因） |
| 已通过其他路径完成重新连接 | `LOGIN:incorrect reconnect_already_resumed` |
| game loop 侧已超过截止时间（deadline） | `LOGIN:incorrect reconnect_aborted` |

**4. resume message 的格式**

`server.rs::build_resume_message`（TCP）与 `crates/rshogi-csa-server-workers/src/reconnect.rs::build_resume_message`（Workers）会将以下内容作为单条多行消息发送：

```
BEGIN Game_Summary
... (受理重新连接时的 position_section，包含 Reconnect_Token: 扩展行)
END Game_Summary
BEGIN Reconnect_State
Current_Turn:<+|->
Black_Time_Remaining_Ms:<u64>
White_Time_Remaining_Ms:<u64>
Current_Turn_Remaining_Ms:<u64>
Last_Move:<csa-move>      ← 仅在存在上一步着法时
END Reconnect_State
```

`BEGIN Reconnect_State` ... `END Reconnect_State` 为本仓库专有，CSA 标准中不存在。

`Black/White_Time_Remaining_Ms` 是已确认走棋后的基本用时台账，不扣除当前这一步已经过的时间。在 Fischer 规则下表示服务器已完成加秒后的 slot。`Current_Turn_Remaining_Ms` 是发送时刻当前行棋方的剩余时间预算，包含读秒、加秒、计时舍入与重新连接补偿，且已扣除已用时间，但不包含通信余量。TCP 在发送前直接根据已固定的行棋期限计算；Workers 不会复用已保存快照（snapshot）中的旧计时状态，而是基于已计入补偿的 core 进行计算。

客户端将该扩展值减去接收后的已用时间和通信余量，作为临时搜索上限使用。不会对基本用时台账进行叠加扣减，收到当前行棋方的走棋广播后即解除该上限。每次重新连接都会用新值替换，因此即使多次重新连接也不会重复扣减。旧客户端可将其作为未知扩展行忽略，但要防止高估剩余时间仍需更新客户端。若旧服务器未发送该行，新客户端将继续按原有台账进行计算。由于无法将从发送到接收的延迟计入该值，因此需预留通信余量。

TCP 的重新连接宽限期不会暂停计时。宽限期内仍会继续处理在线对手的走棋与认输，以及计时到期时的超时判负，且不会将等待重新连接的时间计入走棋消耗时间。重新连接的成功响应与状态重发由驱动对局的任务执行，返回反映宽限期内走棋后的棋盘、最后一步着法及行棋方。在计时期限与宽限期限中，以先到期者为准；若同时到期，则优先判定为超时判负。若期限到期与重新连接发生竞态，则优先执行到期处理，终局后不再受理重新连接。重发失败时会关闭该连接，并仅在原宽限期限内接受重试。即使双方均断线，原宽限期限与计时期限也不会延长。

### 9.2 Lobby 匹配 (`MATCHED <room_id> <color>`) `**`

仅限 Workers 的专有路径。与 CSA 标准的 LOGIN 属于不同体系（`/ws/lobby` 路由），流程为：2 个客户端各自发送 `LOGIN_LOBBY <handle>+<game_name>+<color> <password>` 完成配对 → 签发 `room_id` → 通知 `MATCHED <room_id> <color>` → 连接到常规 GameRoom DO。

| 行 | 作用 | 生成 / 受理位置 |
|---|---|---|
| `LOGIN_LOBBY <handle>+<game_name>+<color> <password>` | 加入队列 | [`crates/rshogi-csa-server-workers/src/lobby_protocol.rs`](../../crates/rshogi-csa-server-workers/src/lobby_protocol.rs) 的 `parse_login_lobby` |
| `LOGOUT_LOBBY` | 离开队列 | [`crates/rshogi-csa-server-workers/src/lobby.rs`](../../crates/rshogi-csa-server-workers/src/lobby.rs) 的 `LobbyDO::handle_queued_line`（`LOGOUT_LOBBY` 分支） |
| `LOBBY_PONG` | 客户端 → 服务器。更新公开队列中该客户端最近一次确认存活的时间戳，在休眠恢复后也能维持 TTL。由客户端定期发送（服务器不发送 `LOBBY_PING`） | `lobby.rs::Lobby::handle_queued_line`（`LOBBY_PONG` 分支） |
| `LOGIN_LOBBY:<handle> OK` | 队列注册成功 | `lobby_protocol.rs::build_login_ok_line` |
| `LOGIN_LOBBY:incorrect <reason>` | 注册失败（`reason` 参见 `lobby_protocol.rs::LoginLobbyError::reason`） | `lobby_protocol.rs::build_login_incorrect_line` |
| `MATCHED <room_id> <color>` | 配对成立。`<room_id>` 为 `lobby-<game_name>-<32hex>`（`lobby_protocol.rs::build_room_id`） | `lobby_protocol.rs::build_matched_line` |

详细设计参见 [`lobby_design.md`](lobby_design.md)，运维 runbook 参见 [`lobby_e2e_runbook.md`](lobby_e2e_runbook.md)。

### 9.2.1 Workers 的私人对局

仅在 `PRIVATE_CHALLENGE_ENABLED=true` 的环境中可用，默认禁用。邀请方在 `/ws/lobby` 发送以下内容，并将返回的 token 分享给对手。`<clock_preset>` 需指定运维侧在 `CLOCK_PRESETS` 中已注册的名称。

```text
CHALLENGE_LOBBY alice bob black <clock_preset>
CHALLENGE_LOBBY:OK <token> 3600
```

期望执色为 `black` / `white` / `free`。末尾可指定起始局面的 SFEN，省略时为无让子的初始局面。计时规则与起始局面在发出邀请时即固定，不使用 Buoy 的局面与剩余次数。响应末尾的数值为有效期秒数（`CHALLENGE_TTL_SEC`，默认 3600）。

双方在各自的 Lobby 连接中发送以下内容。私人对局（private）的 Lobby LOGIN 仅受理 `free`。

```text
LOGIN_LOBBY alice+private-<token>+free <password>
LOGIN_LOBBY:alice OK
```

当对手也完成 LOGIN 后，双方均会收到 `MATCHED <room_id> <color>`，随后 Lobby 连接关闭。`<room_id>` 是由 token 的哈希派生的标识符。双方连接至 `/ws/<room_id>`，并使用所通知的执色按常规方式 LOGIN，例如 `LOGIN alice+private-<token>+black <password>`。对手也完成 LOGIN 后会收到 Game_Summary，与常规对局一样在双方发送 `AGREE` 后开始对局。GameRoom 仅受理受邀 handle、分配执色与 token 三者匹配的组合。token 既不会保存在 Game_Summary 中，也不会保存在棋谱或公开索引的对局名中。

- 以下情况会被拒绝：向自己发出邀请、未受邀的 handle、已过期或已消耗的 token。
- 若在等待期间断线，可在有效期内使用同一 token 重新连接。当原连接仍存活时，同一 handle 的重复 LOGIN 会被以 `already_logged_in` 拒绝。
- `match_start_failed` 表示 GameRoom 准备失败。双方的等待连接都会关闭，因此双方需使用同一 token 从 Lobby 重新连接。
- token 仅在匹配成立时消耗一次。`match_cancelled` 表示匹配成立处理失败。若在 token 消耗后的启动或通知阶段失败，系统会尝试取消房间，此时需重新发出邀请。发生内部通信故障时不保证取消完成。即使在收到 `MATCHED` 后对手未到达，也应关闭连接并在与对手确认后重新发出邀请。不保证通知与网络投递的原子性。
- 匹配成立后，除邀请剩余时间外另设有 60 秒的加入宽限期。双方需在此期限内向 GameRoom 完成 LOGIN。已开始对局的后续进行以及已配置的重新连接宽限期不适用此期限。
- 以 `private-` 开头的房间名与对局名保留给私人对局使用，作为常规对局直接 LOGIN 会被拒绝。
- 未消耗的邀请数量上限为 `LOBBY_QUEUE_SIZE_LIMIT`（默认 100）。达到上限时返回 `CHALLENGE_LOBBY:incorrect queue_full`。

handle 的身份验证与常规 LOGIN 一样依赖于 `WORKERS_HANDLE_AUTH`。未配置白名单（whitelist）的 handle 属于自报身份，私人对局本身不会加强身份验证。请勿公开 token 与连接信息。私人对局仅用于限制参与者，并不意味着棋谱或观战为非公开状态。公开范围需另行在 [访问控制](viewer_access_control.md) 中配置。TCP 的 `%%CHALLENGE` 与 Workers 的 Lobby 命令属于不同路径。

### 9.3 Floodgate opt-in gate

opt-in 标志（`--allow-floodgate-features` / 环境变量）限制的不是 **命令本身**，而是 **启动时各项配置（持久化等级分存储 / history / 调度器 / 断线判负确认等）的启用**。

具体行为如下：

- `%%FLOODGATE rating <handle>` 始终会被受理，并直接返回 `rate_storage.load()` 的结果（TCP `server.rs` 的 `FloodgateRating` 分支）。若未接入持久化等级分存储，则会回退为 `NOT_FOUND` 响应。
- `%%FLOODGATE history [N]` 也始终会被受理（TCP `server.rs` 的 `FloodgateHistory` 分支）。未接入 `history_storage` 时返回 `##[FLOODGATE] history ERROR not_configured`。
- 若请求了需要 opt-in 的配置（启动 `JsonlFloodgateHistoryStorage`、启动调度器、断线判负确认等），但启动时仍保持 `allow_floodgate_features=false`，TCP 的 `server.rs::prepare_runtime` 会返回 `Err` 并终止进程。

opt-in 标志所控制的字段集合（`FloodgateFeatureIntent`）与校验逻辑（`validate_floodgate_feature_gate`）的权威定义位于 core crate 中的 [`crates/rshogi-csa-server/src/config.rs`](../../crates/rshogi-csa-server/src/config.rs)。各前端（frontend）推导“配置 → 请求集合（intent）”的路径各自独立：TCP 统一汇总在 `crates/rshogi-csa-server-tcp/src/server.rs::floodgate_intent_from_config` 一处，Workers 则在解析环境变量时内联构造 `FloodgateFeatureIntent`（`crates/rshogi-csa-server-workers/src/game_room.rs::resolve_reconnect_grace` / `resolve_floodgate_history_storage`、[`crates/rshogi-csa-server-workers/src/games_index.rs`](../../crates/rshogi-csa-server-workers/src/games_index.rs)）。

### 9.4 Clock 扩展 (`Time_Unit:1msec` / `countdown_msec`) `**`

本仓库专有扩展的计时器变体（clock variant）`countdown_msec` 会在 `Game_Summary` 中输出 `Time_Unit:1msec`。这是原版 Floodgate 中不存在的 1ms 粒度读秒单位，引入该单位是为了在 staging 环境中运行短时间 E2E（如 10s + 100ms 等）。生产环境（production）默认使用与原版 Floodgate 兼容的 `countdown`（`Time_Unit:1sec`），不会输出 `Time_Unit:1msec`。

实现位置：`crates/rshogi-csa-server/src/game/clock.rs::MillisecondsCountdownClock::format_summary`。详细运维方式与各环境差异参见 [`clock_defaults.md`](clock_defaults.md)。

走棋通知与观战快照（snapshot）中的 `T<units>` 遵循 `Time_Unit`（`countdown` / `fischer` 为秒，`countdown_msec` 为毫秒，`stopwatch` 为分钟）。由于 [CSA 标准棋谱格式 V2.2](https://www.computer-shogi.org/protocol/record_v22.html) 的消耗时间固定以秒为单位，保存下来的棋谱中的 `T` 会转换为秒。通信中的 `Time_Unit` 不会改变棋谱的单位。例如，毫秒计时的通知 `T1250` 在棋谱中为 `T1`，分钟计时的通知 `T2` 在棋谱中为 `T120`。

## 10. 相关文档

本文档不涉及实现位置与运维信息，请参阅以下文档：

- [`README.md`](README.md) - 本目录索引
- [`deployment.md`](deployment.md) - Cloudflare Workers 的搭建 / 运维 runbook
- [`lobby_design.md`](lobby_design.md) - LobbyDO 的详细设计
- [`lobby_e2e_runbook.md`](lobby_e2e_runbook.md) - Lobby 匹配的实机 E2E 运维
- `.claude/skills/csa-e2e/SKILL.md` - Workers deploy 环境下的实机对局场景集
- [`viewer_access_control.md`](viewer_access_control.md) - viewer / spectate API 的 access control 运维
- [`../csa-client.md`](../csa-client.zh-CN.md) - CSA client (`csa_client`) 的使用方法

在 Workers 的毫秒时钟下，保存棋谱时会为每一步附上 `'RSHOGI_TIME_MS:<ms>` 注释，以保留重新连接补偿后的消耗时间。终局后的观战 snapshot 会根据该值恢复毫秒精度。标准的 `T` 行仍以秒为单位，不含注释的已有棋谱将以秒精度恢复。

### 分先后手的时钟

在实际生效的总基本用时不同的对局中，不发送通用的 `BEGIN Time`，而是发送 `BEGIN Time+` / `END Time+` 与 `BEGIN Time-` / `END Time-`。每个块按相同顺序包含 `Time_Unit`、`Total_Time`、`Byoyomi` 或 `Increment`、`Least_Time_Per_Move`。若双方时钟相同，则使用原有的通用块。指定方法请参阅 [时钟设置](clock_defaults.md#先後別の総持ち時間)。
