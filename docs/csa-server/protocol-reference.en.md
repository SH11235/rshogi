<!-- i18n-source: 599f3b5fa27e7f652e82db6697f1dbc31e36bc22 -->
[日本語](protocol-reference.md) | **English** | [简体中文](protocol-reference.zh-CN.md) | [繁體中文](protocol-reference.zh-TW.md)

# rshogi-csa-server Protocol Reference

User-facing reference for the CSA protocol dialect spoken by `rshogi-csa-server` (the core crate shared by TCP and Cloudflare Workers) and `rshogi-csa-server-tcp` / `rshogi-csa-server-workers` built on top of it. Its goal is to give OSS users a single overview of what can be sent and what comes back when connecting to rshogi-oss from a CSA client, along with implementation locations (file + symbol name).

Implementation locations are indicated by **symbol name rather than line number** (`file::function` / `file::Type::method` / `file::module`). Line numbers are omitted because they go stale as code is edited. To look up a line from a symbol name, grep with something like `rg "fn parse_command\("`.

The `*` mark indicates an extension specific to this repository, and `**` indicates a repository-specific extension that intentionally deviates from CSA v1.2.1 standard compatibility (added for Floodgate-family compatibility).

## 1. Scope of This Document

| Included | Not Included |
|---|---|
| Scope of standard CSA commands (LOGIN / AGREE / Move / TORYO / KACHI / CHUDAN) accepted by this repository | Protocol design meeting notes and historical background |
| x1 extension commands (`%%WHO` to `%%FLOODGATE rating`) and response framing | Parameters and URLs of individual deployment environments |
| Repository-specific extensions (`Reconnect_Token` / `BEGIN Reconnect_State` / Lobby `MATCHED`) | How to operate the Floodgate opt-in gate (separate doc) |
| Implementation location of each command (file + symbol name) | TCP / Workers deployment procedures (separate doc) |

General CSA protocol specifications and upstream Floodgate operations are delegated to the external references in §2; this document treats the vocabulary accepted and returned by this repository's implementation as a contract.

## 2. External Specification References

This repository's implementation uses the following public specifications and compatible implementations as its starting point. For details of standard command interpretation not documented in this repository (such as the representation of `T<units>` or the required key order in `Game_Summary`), refer to these primary sources.

| Type | Name | Primary Purpose |
|---|---|---|
| Public specification | CSA Communication Protocol ([`computer-shogi.org/protocol`](http://www2.computer-shogi.org/protocol/)) | Primary specification for LOGIN / Game_Summary / move tokens |
| Compatible implementation | Ruby [shogi-server](https://github.com/TadaoYamaoka/shogi-server) | Behavioral reference for x1 extensions (`%%WHO`, etc.) and Floodgate-equivalent matchmaking implementation |
| Compatible deployment | Floodgate (`wdoor.c.u-tokyo.ac.jp`) | Representative public server for connection verification. Although this repository is an independent server implementation, `%%FLOODGATE history` / `%%FLOODGATE rating` / Lobby matchmaking follow its operational conventions |

## 3. Wire Format Overview

- Line-oriented. 1 message = 1 line. The receiver accepts both CR and LF. The trailing line ending on the sender side differs by frontend:
  - **TCP**: Appends CRLF (`\r\n`) (`TcpTransport::send_line` in [`crates/rshogi-csa-server-tcp/src/transport.rs`](../../crates/rshogi-csa-server-tcp/src/transport.rs)).
  - **Workers**: Appends LF (`\n`) only (thin wrappers `crates/rshogi-csa-server-workers/src/game_room.rs::send_line` and `crates/rshogi-csa-server-workers/src/lobby.rs::send_line`).
- Single-line parsing is handled by `parse_command` in [`crates/rshogi-csa-server/src/protocol/command.rs`](../../crates/rshogi-csa-server/src/protocol/command.rs), and client-side message serialization is handled by `serialize_client_command` in the same file. Both uphold the roundtrip property `parse_command(serialize(c)) == c` across all major variants via tests (`command.rs::tests::parse_then_serialize_then_parse_is_stable_for_all_variants`).
- An empty line (newline only) is a keep-alive (`ClientCommand::KeepAlive`).
- Server-to-client responses mix two formats: standard CSA responses (e.g., `LOGIN:alice OK` / `START:<game_id>`) and `##[<TAG>] ... ##[<TAG>] END` introduced for x1 extensions. The `##` prefix is a repository extension, whereas the `#` prefix (`#WIN`, etc.) is a standard CSA game-end code.

## 4. Standard CSA Commands (client → server)

All are accepted by `command.rs::parse_command`.

| Line | Accepted | Notes |
|---|---|---|
| `LOGIN <name> <password>` | ✅ | Joins a game in normal mode. Password storage is shogi-server compatible ([`crates/rshogi-csa-server-tcp/src/auth.rs`](../../crates/rshogi-csa-server-tcp/src/auth.rs)) |
| `LOGIN <name> <password> x1` | ✅ | Requests x1 extension mode (the x1 token branch in `command.rs::parse_command`). On **TCP**, only sessions with this flag set accept global query commands such as `%%WHO` / `%%LIST` (TCP `server.rs::run_waiter`). **Workers** neither stores nor checks the `x1` flag itself, so global query commands are not wired regardless of whether the flag is present (see §5 for details) |
| `LOGIN <name> <password> reconnect:<game_id>+<token>` `**` | ✅ | Reconnection path (§9.1). Mutually exclusive with `x1` (same branch in `parse_command`) |
| `LOGOUT` | ✅ | Rejects extra tokens |
| `AGREE [<game_id>]` | ✅ | `None` when `<game_id>` is omitted |
| `REJECT [<game_id>]` | ✅ | Same as above |
| `<sign><from><to><PT>[,T<units>][,'<comment>]` | ✅ | Move. Leading `+`/`-` determines sente/gote. `'<comment>` is a Floodgate extension comment (PV, etc.). **`T<units>` is accepted for CSA compatibility but is not reflected in the server clock**: elapsed time is computed server-side from `now_ms - move_started_at` in `crates/rshogi-csa-server/src/game/room.rs::GameRoom::handle_move`. `command.rs::parse_move` extracts only `<token>` and `'<comment>` |
| `%TORYO` / `%KACHI` / `%CHUDAN` | ✅ | Resignation / entering king declaration / suspend |
| Empty line | ✅ | keep-alive (`ClientCommand::KeepAlive`) |

Standard server-to-client responses and their implementation locations in this repository (shown by function / type name):

| Response | Meaning | Generation Location |
|---|---|---|
| `LOGIN:<echo> OK` | Authentication succeeded (new game join path). `<echo>` is **the bare `<handle>` on TCP** (sent as the LOGIN success response in `crates/rshogi-csa-server-tcp/src/server.rs::handle_connection`), and **on Workers echoes the raw `<handle>+<game_name>+<color>` received in the LOGIN line** (`LoginReply::Ok::to_line` in [`crates/rshogi-csa-server-workers/src/session_state.rs`](../../crates/rshogi-csa-server-workers/src/session_state.rs), called from `crates/rshogi-csa-server-workers/src/game_room.rs::GameRoom::handle_login`). See §9.1 for echo rules on the reconnection path (only Workers normalizes the color token) | TCP `server.rs::handle_connection` / Workers `session_state.rs::LoginReply` |
| `LOGIN:incorrect [<reason>]` | Authentication failed. `<reason>` is a repository extension returning `unknown_game_name` / `already_logged_in` / `rate_limited retry_after=<sec>` / `reconnect_rejected` / `reconnect_already_resumed` / `reconnect_aborted` / `handle_auth_failed` `*` (`handle_auth_failed` is **Workers only**, returned when a registered handle's password SHA256 does not match in the `WORKERS_HANDLE_AUTH` whitelist [#664](https://github.com/SH11235/rshogi/issues/664), or when all requests are rejected fail-closed due to invalid env JSON. The TCP side does not return this reason) | Rejection paths in TCP `server.rs::handle_connection` (handle parse failure / `parse_handle` failure / `clock_presets` mismatch) and reconnection path `server.rs::handle_reconnect_request`; Workers `game_room.rs::enforce_handle_auth` / `lobby.rs::enforce_lobby_handle_auth` (`handle_auth_failed`) |
| `START:<game_id>` | Game start notification after both players send AGREE | `crates/rshogi-csa-server/src/game/room.rs::GameRoom::handle_agree` |
| `REJECT:<game_id>` | One of the players sent REJECT | Path where the AGREE result is false in TCP `server.rs::drive_game_inner` (branched on the return value of `server.rs::wait_both_agree`) |
| `<token>,T<units>` | Broadcast for a single move (sent to each client / spectator). The `T<units>` value is the elapsed time calculated server-side in `room.rs`, truncated down to the `Time_Unit` unit from `Game_Summary` | `room.rs::GameRoom::handle_move` (creates the broadcast line), TCP `server.rs::parse_move_broadcast` (receiver-side helper) |
| `##[CLOCK] {"black_remaining_ms":<ms>,"white_remaining_ms":<ms>,"side_to_move":"sente"\|"gote","ply":<n>}` `*` | **Workers spectators only**. Sent immediately after any accompanying `'<comment>` line for each `<token>,T<units>` that advances the board—or immediately after the move if there is no comment—carrying the server clock's remaining main time (ms) and the next side to move. `ply` has the same value as that move. The viewer resynchronizes its local countdown anchor to this value on every move, preventing cumulative drift from sub-unit truncation of `T<units>` or network latency. Existing clients can ignore it as an unknown `##[...]` line. Not sent to players or the TCP frontend | Workers `game_room.rs::GameRoom::dispatch_broadcasts` / `spectator_snapshot.rs::build_spectator_clock_update` |
| `'<comment>` | Accompanying line **for spectators only**. Delivers the Floodgate evaluation score comment (`* <eval> <pv...>`, etc.) attached to the preceding `<token>,T<units>` as a single line only to spectators, excluding players (`BroadcastTarget::Spectators`). It is withheld from players so that engine analysis does not leak to the opponent. Sent at the same ply as the move line; existing viewer clients remain compatible by ignoring lines starting with `'`. Not emitted if the move has no comment | `room.rs::GameRoom::apply_move` (appended when a move has a comment), Workers `game_room.rs::dispatch_broadcasts`→`send_to_spectators` / TCP `server.rs::dispatch` (both via the Spectators path) |

## 5. x1 Extension Commands

Extension commands prefixed with `%%` beyond the CSA standard. Acceptance conditions differ by frontend:

- **TCP**: Accepted only in sessions where `LOGIN ... x1` succeeded. `crates/rshogi-csa-server-tcp/src/server.rs::run_waiter` treats `%%`-prefixed input from a non-x1 waiter as a disconnection.
- **Workers**: Does not store or check the `x1` flag; the `GameRoom::handle_player_control_command` / `GameRoom::handle_spectator_line` paths in `crates/rshogi-csa-server-workers/src/game_room.rs` process the result of `parse_command` directly. Clients can use the Workers-supported commands listed in the table below without sending `LOGIN ... x1`.

Response framing is shared across frontends: all responses **except `%%VERSION`** follow the `##[<TAG>] ... ##[<TAG>] END` contract in §6. Only `%%VERSION` is a single-line response (`##[VERSION] <impl> <ver>`) without an `END` terminator line (`info.rs::version_lines` returns only one line), so clients must complete reading the response to `%%VERSION` after a single line.

The implementation lives in `command.rs::parse_x1` for parsing, and in [`crates/rshogi-csa-server/src/protocol/info.rs`](../../crates/rshogi-csa-server/src/protocol/info.rs) and each frontend's session loop ([`crates/rshogi-csa-server-tcp/src/server.rs`](../../crates/rshogi-csa-server-tcp/src/server.rs), [`crates/rshogi-csa-server-workers/src/game_room.rs`](../../crates/rshogi-csa-server-workers/src/game_room.rs)) for response-line generation.

**Frontend support matrix**: Parsing of x1 commands itself is centralized in the core crate (`parse_x1` above), but **which commands are actually answered is independent per frontend**. Because Workers uses a DO architecture scoped to a single game room, global query commands (`%%WHO` / `%%LIST` / `%%SHOW` / `%%VERSION` / `%%HELP` / `%%FLOODGATE ...`) are not wired up.

| Command | Description | TCP | Workers | Response Line Generation |
|---|---|---|---|---|
| `%%WHO` | List of logged-in players. `##[WHO] <name> <status>` sorted ascending by name, terminated by `##[WHO] END` | ✅ | ❌ | `info.rs::who_lines` |
| `%%LIST` | List of active games. `##[LIST] <game_id> <black> <white> <game_name> <started_at>` + END | ✅ | ❌ | `info.rs::list_lines` |
| `%%SHOW <game_id>` | Summary of a single game. Returns `##[SHOW] NOT_FOUND <game_id>` followed by END if not registered | ✅ | ❌ | `info.rs::show_lines` |
| `%%MONITOR2ON <game_id>` | Subscribe to spectating (start receiving broadcasts). Responds with `##[MONITOR2] BEGIN <id>` / not found `##[MONITOR2] NOT_FOUND <game_id>` / duplicate `##[MONITOR2] BUSY <game_id>`. `<id>` is **the requested `<game_id>` on TCP**, and **`monitor_id` on Workers (active_game_id if present, otherwise `room_id`)**. The **Workers snapshot body** (between `BEGIN` and `END`) streams each move as `<token>,T<units>` (`T<units>` recalculated from `at_ms` deltas) following the Game_Summary block, appending a single `'<comment>` line immediately after any move with a comment (same format as spectator-only comment lines in live broadcasts). For a finished-game DO, a result code line (such as `#RESIGN`) is appended at the end | ✅ | ✅ (spectator path) | `ClientCommand::Monitor2On` arm in TCP `server.rs` / `Monitor2On` arm in Workers `game_room.rs::GameRoom::handle_spectator_line`; snapshot body via `spectator_snapshot.rs::build_spectator_snapshot` |
| `%%MONITOR2OFF <game_id>` | Unsubscribe from spectating. Responds with `##[MONITOR2OFF] <id>` + END (`<id>` follows the same rule as §MONITOR2ON: `<game_id>` on TCP, `monitor_id` on Workers). On Workers, if an unregistered `<game_id>` is passed, there is a path that returns `##[MONITOR2OFF] NOT_FOUND <requested>` + END | ✅ | ✅ (spectator path) | `Monitor2Off` arm in TCP `server.rs` / `Monitor2Off` arm in Workers `game_room.rs::GameRoom::handle_spectator_line` |
| `%%CHAT <message>` | Broadcast a chat message to the room. Responds with `##[CHAT] OK <game_id>` / `##[CHAT] NOT_MONITORING` when not spectating (broadcast format is `##[CHAT] <handle>: <message>`) | ✅ | ✅ (player + spectator) | `Chat` arm in TCP `server.rs` / `Chat` arm in Workers `game_room.rs` (player + spectator paths) |
| `%%VERSION` | Implementation name + version on a single line: `##[VERSION] rshogi-csa-server <CARGO_PKG_VERSION>`. **Unlike other x1 responses, has no END terminator line** (exception in §6) | ✅ | ❌ | `info.rs::version_lines` |
| `%%HELP` | List of accepted commands (unified under `advertise == accept`) | ✅ | ❌ | `info.rs::help_lines` |
| `%%SETBUOY <game_name> <moves...> <count>` | Register a buoy. **Requires admin privilege**: handle equality against `config.admin_handles` on TCP, or a preceding successful `%%ADMIN <token>` in the same session on Workers ([#621](https://github.com/SH11235/rshogi/issues/621), [`admin_auth.md`](admin_auth.md)). Responds with `##[SETBUOY] OK <buoy> <count>` / `PERMISSION_DENIED` / `ERROR <buoy> <reason>` | ✅ | ✅ (player path) | `SetBuoy` arm in TCP `server.rs` / `SetBuoy` arm in Workers `game_room.rs::GameRoom::handle_player_control_command` |
| `%%DELETEBUOY <game_name>` | Delete a buoy. Requires admin privilege (on Workers, requires passing `%%ADMIN <token>`, [`admin_auth.md`](admin_auth.md)). Responds with `##[DELETEBUOY] OK/PERMISSION_DENIED/ERROR` | ✅ | ✅ (player path) | `DeleteBuoy` arm in TCP `server.rs` / `DeleteBuoy` arm in Workers `game_room.rs` |
| `%%ADMIN <token>` `*` (Workers only) | Elevate to admin privilege within the same session ([#621](https://github.com/SH11235/rshogi/issues/621)). Performs a constant-time comparison of `token` against `ADMIN_API_TOKEN` (Cloudflare secret); returns `##[ADMIN] OK` on match, and uniformly returns `##[ADMIN] PERMISSION_DENIED` otherwise (token mismatch / secret not configured / missing token part) so as not to leak whether the admin command is recognized or configured. Expires on session close. See [`admin_auth.md`](admin_auth.md) for details | ❌ (TCP manages this separately via `admin_handles`) | ✅ (player path) | Workers `admin_auth.rs::parse_admin_line` + `game_room.rs::handle_admin_elevation` |
| `%%GETBUOYCOUNT <game_name>` | Query remaining buoy count. Responds with `##[GETBUOYCOUNT] <buoy> <n>` / `NOT_FOUND` / `ERROR` | ✅ | ✅ (player path) | `GetBuoyCount` arm in TCP `server.rs` / `GetBuoyCount` arm in Workers `game_room.rs` |
| `%%FORK <source_game> [<buoy_name>] [<nth_move>]` | Derive a buoy from a past game. Disambiguation rule: if the 2nd token is numeric, it is interpreted as `nth_move` (see doc comment on `command.rs::ClientCommand::Fork`) | ✅ | ✅ (player path) | `Fork` arm in TCP `server.rs` / `Fork` arm in Workers `game_room.rs` |
| `%%FLOODGATE history [N]` `*` | Latest N entries of Floodgate game history. When `limit` is omitted, the frontend defaults to 10 entries | ✅ | ❌ | `info.rs::floodgate_history_lines` |
| `%%FLOODGATE rating <handle>` `*` | Single player's rate / wins / losses / last_game_id / last_modified | ✅ | ❌ | `info.rs::floodgate_rating_lines` |

On TCP, `%%CHAT` accepts up to 64 KiB total including the broadcast line with the handle name and the trailing CR.
In UTF-8 byte count, the condition is `message.len() + handle.len() + 12 <= 65536`.
When exceeded, the server returns `##[CHAT] TOO_LONG` and `##[CHAT] END` to the sender, and neither truncates nor broadcasts the body.
Connections for the sender and other spectators remain open. This limit applies to the TCP frontend.

`%%HELP` is implemented under the `advertise == accept` principle, so the one-line summaries in `%%HELP` always match the commands listed in this table (the list in `info.rs::help_lines` and the `match` arms in `command.rs::parse_x1` are tied together by `info.rs::tests::help_lines_cover_currently_wired_commands`). Note that because only the TCP frontend responds to `%%HELP`, do not treat the advertise list in `info::help_lines` as a direct wire contract on Workers.

## 6. Server Response Framing

Common framing convention for x1 extension command responses:

- A response consists of one or more body lines plus a terminator line.
- Even when the body is empty (e.g., no games being spectated or `%%LIST` returning 0 entries), the terminator line is always emitted.
- Each response has a **framing key**, and the terminator line is represented as the framing key followed by an ASCII space + `END`. The framing key is normally `##[<TAG>]`, except for the `%%FLOODGATE` family, which includes a fixed suffix keyword (`history` / `rating`) so that `##[FLOODGATE] history` / `##[FLOODGATE] rating` as a whole acts as the framing key.

| Command | Framing Key | Terminator Line |
|---|---|---|
| `%%WHO` / `%%LIST` / `%%SHOW` / `%%HELP`, etc. | `##[<TAG>]` | `##[<TAG>] END` |
| `%%MONITOR2ON` (response tag is `MONITOR2`) | `##[MONITOR2]` | `##[MONITOR2] END` |
| `%%MONITOR2OFF` | `##[MONITOR2OFF]` | `##[MONITOR2OFF] END` |
| `%%FLOODGATE history [N]` | `##[FLOODGATE] history` | `##[FLOODGATE] history END` |
| `%%FLOODGATE rating <handle>` | `##[FLOODGATE] rating` | `##[FLOODGATE] rating END` |

`<TAG>` (the contents of `##[ ... ]`) consists only of ASCII uppercase letters, digits, and `_`. The contract that field values contain no ASCII whitespace (e.g., each field of `FloodgateHistoryEntry`) is enforced by `debug_assert!` in `info.rs::floodgate_history_lines` / `info.rs::floodgate_rating_lines` so that line framing cannot break.

**Exception**: Only `%%VERSION` is a single-line response (`##[VERSION] <impl> <ver>`) with no terminator line (`info.rs::version_lines` returns only one line). Because it is a lightweight query that simply returns the Cargo.toml version on a single line with no field structure, framing is omitted. Clients can safely delimit multi-line responses by completing `%%VERSION` after reading one line and reading up to the framing key's terminator line for all other x1 commands.

Other `##`-prefixed responses (operational notifications outside the table above):

| Response | Purpose | Generated At |
|---|---|---|
| `##[NOTICE] server shutting down` `*` | TCP server graceful shutdown notification | shutdown path in TCP `server.rs` |
| `##[NOTICE] session evicted by duplicate login` `*` | Notification to the previous session on duplicate login | duplicate login path in TCP `server.rs` |
| `##[ERROR] buoy '<name>' exhausted` `*` | Rejection of startup when remaining buoy count is 0 | buoy startup path in TCP `server.rs` |
| `##[ERROR] scheduled match aborted: ...` `*` | Game abort caused by the scheduler | [`crates/rshogi-csa-server-tcp/src/scheduler.rs`](../../crates/rshogi-csa-server-tcp/src/scheduler.rs) |

## 7. Game_Summary Block

Construction of the CSA v1.2.1 standard `BEGIN Game_Summary` / `END Game_Summary` block is centralized in [`crates/rshogi-csa-server/src/protocol/summary.rs`](../../crates/rshogi-csa-server/src/protocol/summary.rs).

| Function | Purpose |
|---|---|
| `summary.rs::GameSummaryBuilder::build_for(you)` | For players (includes `Your_Turn:`) |
| `summary.rs::GameSummaryBuilder::build_for_spectator(black_ms, white_ms)` `*` | For spectators. Omits `Your_Turn:` and appends `Black_Time_Remaining_Ms:` / `White_Time_Remaining_Ms:` at the end |
| `summary.rs::standard_initial_position_block` | Standard starting position `BEGIN Position` ... `END Position` |
| `summary.rs::position_section_from_sfen` | Position block from an arbitrary SFEN |

`build_for` emits the CSA v1.2.1 standard fields in the following order: `Protocol_Version` → `Protocol_Mode` → `Format` → `Declaration` (`Jishogi 1.1` only under the 27-point entering-king declaration rule) → `Game_ID` → `Name+` → `Name-` → `Your_Turn` → `Rematch_On_Draw` → `To_Move` → `BEGIN Time` ... `END Time` → `BEGIN Position` ... `END Position` → (repository extensions) `Entering_King_Rule:` → `Reconnect_Token:` → `END Game_Summary`. This order is pinned by `summary.rs::tests::build_for_includes_required_csa_fields_in_order`.

The `Entering_King_Rule:` extension line advertises the entering king rule used for `%KACHI` evaluation as a USI token (`CSARule24` / `CSARule27`, etc., via `EnteringKingRule::to_usi`). Because the CSA standard `Declaration:` only has a token for the 27-point rule, this line is always emitted in order to accurately convey the 24-point rule and others as well. csa_client interprets this line (falling back to `Declaration:Jishogi 1.1` → 27-point rule if absent) and injects it into the engine via `setoption` when `EnteringKingRule` is not explicitly specified in the config.

## 8. Game-End Messages

Fourfold repetition is judged on the 4th occurrence of a position with the same board, pieces in hand for both sides, and side to move across the entire game history, including the starting position. Cycles longer than 16 plies are also covered. If every move played by one side across the entire span covering all 4 occurrences is a check, the checking side loses by foul; the game does not end on the 1st or 2nd cycle. If the checks are interrupted along the way, it becomes a normal fourfold repetition. The conditions follow [Article 8 and Article 10, Paragraph 10 of the Japan Shogi Association Game Rules](https://www.shogi.or.jp/match/taikyoku_rules/).

Rather than replaying the game, this server ends a normal fourfold repetition with `#DRAW` per the existing specification. On a cold start, history is restored by replaying all moves from the starting SFEN, so restoring from only the final SFEN will not produce the same ruling. The legacy behaviors of "ending the game after 1 cycle of perpetual check" and "reusing the 16-ply search window" are not used.

Generated in [`crates/rshogi-csa-server/src/game/result.rs`](../../crates/rshogi-csa-server/src/game/result.rs). The transmission order strictly enforces **"(a) game-end reason code → (b) win/loss code"**. The mapping is defined in `result.rs::GameResult::server_messages`:

| `GameResult` variant | Game-end reason line | To winner / loser / spectators |
|---|---|---|
| `Toryo` (`%TORYO`) | `#RESIGN` | Winner `#WIN` / Loser `#LOSE` / Spectators `#WIN` |
| `TimeUp` | `#TIME_UP` | Same as above |
| `IllegalMove` (Generic / Uchifuzume / IllegalKachi) | `#ILLEGAL_MOVE` | Same as above |
| `Kachi` (`%KACHI` valid) | `#JISHOGI` | Same as above |
| `OuteSennichite` (perpetual check) | `#OUTE_SENNICHITE` | Same as above (checking side is the loser) |
| `Sennichite` (normal fourfold repetition) | `#SENNICHITE` | `#DRAW` to All |
| `MaxMoves` | `#MAX_MOVES` | `#CENSORED` to All |
| `Abnormal { winner: Some(_) }` | `#ABNORMAL` | Delivered as a pair with win/loss |
| `Abnormal { winner: None }` | `#ABNORMAL` | Only `#ABNORMAL` to All |

`result.rs::pair_win_lose` centralizes building the 2 lines (reason + win/loss) for the 3 destinations (winner, loser, and spectators).

## 9. Repository-Specific Extensions

Assuming that CSA v1.2.1 standard-compatible clients can ignore unknown keys and unknown lines, all extensions are integrated as **appended lines / appended blocks** in positions that do not break the standard flow.

### 9.1 Reconnection (Reconnect_Token / `BEGIN Reconnect_State`) `**`

When one of the players disconnects during a game, they can log in again within the grace period configured by `RECONNECT_GRACE_SECONDS` and resume the game.

**1. Starting point: Embed an extension line at the end of Game_Summary when a game starts**

`summary.rs::GameSummaryBuilder::build_for` outputs the following after `END Position` and immediately before `END Game_Summary`, only when `black_reconnect_token` / `white_reconnect_token` is `Some`. Because it is appended after the standard fields, CSA v1.2.1-compatible clients can ignore it:

```
Reconnect_Token:<32 hex>
```

`<32 hex>` is a fixed 32-character string of `[0-9a-f]` (lowercase hex representation of a 128-bit random number). `crates/rshogi-csa-server/src/types.rs::ReconnectToken::generate` expands 16 bytes from `rand::random()` into 32 hex characters. Clients must store and send the value verbatim without truncation.

**2. Client-side re-login**

The disconnected client sends the following over a new TCP session:

```
LOGIN <handle>+<game_name>+<color> <password> reconnect:<game_id>+<token>
```

`<handle>+<game_name>+<color>` passes through the same `crates/rshogi-csa-server-tcp/src/server.rs::parse_handle` as a normal LOGIN, so it cannot be omitted even in a reconnection request. Sending a bare `<handle>` is rejected with `LOGIN:incorrect` even if accompanied by a `reconnect:` token. It is mutually exclusive with the `x1` mode flag. `<game_id>` is the value received in `Game_ID:` of Game_Summary, and `<token>` is the 32 characters received in `Reconnect_Token:`.

**3. Server-side evaluation and response**

For TCP, `crates/rshogi-csa-server-tcp/src/server.rs::handle_reconnect_request`, and for Workers, `crates/rshogi-csa-server-workers/src/game_room.rs::GameRoom::handle_reconnect_request`, look up games in their grace period and accept the request only if handle, color, and token all match.

| Evaluation | Response |
|---|---|
| token matches | For TCP: transport handoff → game owner checks deadline → `LOGIN:<echo> OK` → latest resume message. For Workers: `LOGIN:<echo> OK` → resume message. TCP uses a bare handle (same as §4), while Workers uses the `<handle>+<game_name>+<color>` format, but **the color token is normalized via `color_to_str`** (`black` / `white`), so even if an alias such as `b` or `sente` is sent in the reconnect LOGIN line, the server responds with `black`. Note that this differs from the new LOGIN path (§4), which echoes the raw input as-is |
| game_id not found / handle or color mismatch / token mismatch | `LOGIN:incorrect reconnect_rejected` (reasons are merged to prevent side-channel leaks) |
| already reconnected via another path | `LOGIN:incorrect reconnect_already_resumed` |
| game loop has already passed the deadline | `LOGIN:incorrect reconnect_aborted` |

**4. Resume message format**

`server.rs::build_resume_message` (TCP) and `crates/rshogi-csa-server-workers/src/reconnect.rs::build_resume_message` (Workers) send the following as a single multi-line message:

```
BEGIN Game_Summary
... (position_section at the time reconnection is accepted, including the Reconnect_Token: extension line)
END Game_Summary
BEGIN Reconnect_State
Current_Turn:<+|->
Black_Time_Remaining_Ms:<u64>
White_Time_Remaining_Ms:<u64>
Current_Turn_Remaining_Ms:<u64>
Last_Move:<csa-move>      ← only when there is a previous move
END Reconnect_State
```

`BEGIN Reconnect_State` ... `END Reconnect_State` is specific to this repository and does not exist in the CSA standard.

`Black/White_Time_Remaining_Ms` is the main time ledger after confirmed moves and does not deduct the elapsed time of the current turn. Under Fischer increment, it represents the server's slot with the increment already added. `Current_Turn_Remaining_Ms` is the remaining time budget for the current turn at the moment of transmission; it includes byoyomi, increment, clock rounding, and reconnection compensation, with elapsed time already deducted. It does not include communication margin. TCP calculates it immediately before sending from the fixed turn deadline, while Workers computes it from the post-compensation core rather than reusing a stale clock inside a saved snapshot.

The client uses this extension value, minus elapsed time after receipt and communication margin, as a temporary search time cap. It does not double-deduct it from the main time ledger, and lifts the cap once it receives the move broadcast for the current turn. Because each reconnection replaces it with a new value, multiple reconnections do not cause double deduction. Older clients can ignore it as an unknown extension line, though a client update is required to prevent overestimating available time. If an older server does not send this line, newer clients continue using the conventional ledger-based calculation. Since transmission-to-receipt latency cannot be included in the value, a communication margin is reserved.

The TCP reconnection grace period does not pause the clock. During the grace period, the server still processes moves and resignation from the connected opponent and adjudicates any loss on time. Reconnection wait time is not added to the move's elapsed time. The task driving the game sends the reconnection success response and state resend, returning the board, last move, and turn reflecting any moves played during the grace period. Between the clock deadline and the grace deadline, whichever is reached first takes effect; if they occur simultaneously, loss on time takes precedence. If a deadline expiration races with a reconnection, the deadline takes precedence, and reconnections are not accepted after the game ends. If resending fails, that connection is closed, and retries are accepted only within the original grace deadline. Even if both sides disconnect, the original grace and clock deadlines are not extended.

### 9.2 Lobby Matching (`MATCHED <room_id> <color>`) `**`

A Workers-only custom path. Separate from standard CSA LOGIN (`/ws/lobby` route), it follows the flow: two clients send `LOGIN_LOBBY <handle>+<game_name>+<color> <password>` → pairing → `room_id` assignment → `MATCHED <room_id> <color>` notification → normal connection to the GameRoom DO.

| Line | Role | Generation / Handling Location |
|---|---|---|
| `LOGIN_LOBBY <handle>+<game_name>+<color> <password>` | Enqueue | `parse_login_lobby` in [`crates/rshogi-csa-server-workers/src/lobby_protocol.rs`](../../crates/rshogi-csa-server-workers/src/lobby_protocol.rs) |
| `LOGOUT_LOBBY` | Leave queue | `LobbyDO::handle_queued_line` (`LOGOUT_LOBBY` arm) in [`crates/rshogi-csa-server-workers/src/lobby.rs`](../../crates/rshogi-csa-server-workers/src/lobby.rs) |
| `LOBBY_PONG` | client → server. Updates the liveness timestamp in the public queue and maintains the TTL even after waking from hibernation. Sent periodically by the client (the server does not send `LOBBY_PING`) | `lobby.rs::Lobby::handle_queued_line` (`LOBBY_PONG` arm) |
| `LOGIN_LOBBY:<handle> OK` | Queue registration succeeded | `lobby_protocol.rs::build_login_ok_line` |
| `LOGIN_LOBBY:incorrect <reason>` | Registration failed (see `lobby_protocol.rs::LoginLobbyError::reason` for `reason`) | `lobby_protocol.rs::build_login_incorrect_line` |
| `MATCHED <room_id> <color>` | Pairing succeeded. `<room_id>` is `lobby-<game_name>-<32hex>` (`lobby_protocol.rs::build_room_id`) | `lobby_protocol.rs::build_matched_line` |

See [`lobby_design.md`](lobby_design.md) for the detailed design and [`lobby_e2e_runbook.md`](lobby_e2e_runbook.md) for the operational runbook.

### 9.2.1 Workers Private Games

Available only in environments where `PRIVATE_CHALLENGE_ENABLED=true`. Disabled by default. The inviter sends the following on `/ws/lobby` and shares the returned token with the opponent. `<clock_preset>` specifies a name registered in the operator's `CLOCK_PRESETS`.

```text
CHALLENGE_LOBBY alice bob black <clock_preset>
CHALLENGE_LOBBY:OK <token> 3600
```

The preferred color is `black`, `white`, or `free`. A starting position SFEN can be specified at the end; omitting it uses the standard starting position. The clock and starting position are fixed when the invitation is issued, and Buoy positions and remaining counts are not used. The last field of the response is the validity period in seconds (`CHALLENGE_TTL_SEC`, default 3600).

Both players send the following on their respective Lobby connections. Private Lobby LOGIN accepts only `free`.

```text
LOGIN_LOBBY alice+private-<token>+free <password>
LOGIN_LOBBY:alice OK
```

Once both LOGINs are received, both sides receive `MATCHED <room_id> <color>` and the Lobby connections are closed. `<room_id>` is an identifier derived from a hash of the token. Both players connect to `/ws/<room_id>` and perform a normal LOGIN with the notified color, such as `LOGIN alice+private-<token>+black <password>`. Once the opponent also logs in, Game_Summary arrives and the game starts as usual when both sides send `AGREE`. GameRoom accepts only the combination of the invited handle, assigned color, and token. The token is not stored in Game_Summary or in the game name in game records or the public index.

- Self-invitations, uninvited handles, and expired or consumed tokens are rejected.
- If a player disconnects while waiting, they can reconnect with the same token within the validity period. Duplicate LOGINs with the same handle while a connection is alive are rejected with `already_logged_in`.
- `match_start_failed` indicates a failure to prepare GameRoom. Both waiting connections are closed, so both players reconnect from the Lobby using the same token.
- A token is consumed once upon pairing. `match_cancelled` indicates a failure during match finalization. If startup or notification fails after consumption, the server attempts to cancel the room, so issue a new invitation. Completion of cancellation is not guaranteed in the event of an internal communication failure. If you receive `MATCHED` but your opponent does not arrive, close the connection, check with your opponent, and start over with a new invitation. Atomicity between notification and network delivery is not guaranteed.
- After pairing, there is a 60-second join grace period separate from the invitation's remaining lifetime. Both players must LOGIN to GameRoom within this window. This deadline does not apply to continuing a started game or to the configured reconnection grace period.
- Room names and game names starting with `private-` are reserved for private games, and direct LOGIN as a normal game is rejected.
- The number of unconsumed invitations is limited to `LOBBY_QUEUE_SIZE_LIMIT` (default 100). When the limit is reached, `CHALLENGE_LOBBY:incorrect queue_full` is returned.

Handle identity verification relies on the same `WORKERS_HANDLE_AUTH` as normal LOGIN. Handles without a whitelist entry are self-declared, and private games alone do not strengthen identity verification. Do not disclose the token or connection details. Private games restrict participation and do not imply making game records or spectating private. Visibility scope is configured separately in [Access Control](viewer_access_control.md). TCP's `%%CHALLENGE` and Workers' Lobby commands are separate paths.

### 9.3 Floodgate Opt-In Gate

The opt-in flag (`--allow-floodgate-features` / environment variable) gates **enabling startup configurations (persistent rating storage / history / scheduler / disconnect loss finalization, etc.)**, not **the commands themselves**.

Specific behavior:

- `%%FLOODGATE rating <handle>` is always accepted and returns the result of `rate_storage.load()` as-is (the `FloodgateRating` arm in TCP `server.rs`). If persistent rating storage is not wired up, it falls back to a `NOT_FOUND` response.
- `%%FLOODGATE history [N]` is also always accepted (the `FloodgateHistory` arm in TCP `server.rs`). When `history_storage` is not wired up, it returns `##[FLOODGATE] history ERROR not_configured`.
- If started with `allow_floodgate_features=false` while requesting a configuration requiring opt-in (starting `JsonlFloodgateHistoryStorage`, starting the scheduler, disconnect loss finalization, etc.), TCP `server.rs::prepare_runtime` returns `Err` and terminates the process.

The primary source for the field set gated by the opt-in flag (`FloodgateFeatureIntent`) and the validation logic (`validate_floodgate_feature_gate`) is [`crates/rshogi-csa-server/src/config.rs`](../../crates/rshogi-csa-server/src/config.rs) in the core crate. Each frontend derives "configuration → required set (intent)" via a separate path: TCP consolidates it in one place in `crates/rshogi-csa-server-tcp/src/server.rs::floodgate_intent_from_config`, whereas Workers assembles `FloodgateFeatureIntent` inline during env parsing (`crates/rshogi-csa-server-workers/src/game_room.rs::resolve_reconnect_grace` / `resolve_floodgate_history_storage`, [`crates/rshogi-csa-server-workers/src/games_index.rs`](../../crates/rshogi-csa-server-workers/src/games_index.rs)).

### 9.4 Clock Extension (`Time_Unit:1msec` / `countdown_msec`) `**`

The repository-specific clock variant `countdown_msec` outputs `Time_Unit:1msec` in `Game_Summary`. It is a 1ms-granularity byoyomi unit that does not exist in upstream Floodgate, introduced for running short E2E tests (such as 10s + 100ms) in staging environments. Production defaults to upstream Floodgate-compatible `countdown` (`Time_Unit:1sec`) and does not emit `Time_Unit:1msec`.

Implementation location: `crates/rshogi-csa-server/src/game/clock.rs::MillisecondsCountdownClock::format_summary`. See [`clock_defaults.md`](clock_defaults.md) for operational details and per-environment differences.

`T<units>` in move notifications and spectating snapshots follows `Time_Unit` (seconds for `countdown` / `fischer`, milliseconds for `countdown_msec`, minutes for `stopwatch`). Because elapsed time in [CSA Standard Game Record Format V2.2](https://www.computer-shogi.org/protocol/record_v22.html) is fixed in seconds, `T` in saved game records is converted to seconds. The communication `Time_Unit` does not change the unit in the game record. For example, a millisecond-clock notification `T1250` becomes `T1` in the game record, and a minute-clock notification `T2` becomes `T120` in the game record.

## 10. Related Docs

Implementation locations and operational information are not covered in this doc. See the following:

- [`README.md`](README.md) - Index of this directory
- [`deployment.md`](deployment.md) - Cloudflare Workers setup / operations runbook
- [`lobby_design.md`](lobby_design.md) - Detailed design of LobbyDO
- [`lobby_e2e_runbook.md`](lobby_e2e_runbook.md) - Live E2E operations for Lobby matching
- `.claude/skills/csa-e2e/SKILL.md` - Collection of live game scenarios in the Workers deployment environment
- [`viewer_access_control.md`](viewer_access_control.md) - Access control operations for the viewer / spectate API
- [`../csa-client.md`](../csa-client.en.md) - How to use the CSA client (`csa_client`)

With the Workers millisecond clock, each move in the saved game record is annotated with an `'RSHOGI_TIME_MS:<ms>` comment to preserve the elapsed time after reconnection compensation. Post-game spectating snapshots restore millisecond precision from this value. Standard `T` lines remain in seconds, and existing game records without these comments are restored with second-level precision.

### Separate Clocks for Sente and Gote

In games where the effective total main time differs between sides, `BEGIN Time+` / `END Time+` and `BEGIN Time-` / `END Time-` are sent instead of the shared `BEGIN Time`. Each block contains `Time_Unit`, `Total_Time`, `Byoyomi` or `Increment`, and `Least_Time_Per_Move` in the same order. If both sides use the same clock, the conventional shared block is used. See [Clock Settings](clock_defaults.md#先後別の総持ち時間) for how to specify this.
