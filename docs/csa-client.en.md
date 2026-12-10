<!-- i18n-source: 27665d1b613a116859aebf6132d70342abc859f2 -->
[日本語](csa-client.md) | **English** | [简体中文](csa-client.zh-CN.md) | [繁體中文](csa-client.zh-TW.md)

# CSA Game Client (`csa_client`)

A tool for connecting a USI engine to a CSA protocol game server (such as floodgate) from the CLI.
It can run consecutive games in the background without going through a GUI such as Shogidokoro.

## Quick Start

```bash
# 1. Prepare a configuration file (copy the example and edit it)
cp crates/rshogi-csa-client/examples/csa_client.toml.example ~/csa-client.toml
# -> Update server.host, server.id, server.password, and engine.path

# 2. Run
cargo run -p rshogi-csa-client --release -- ~/csa-client.toml --max-games 1
```

Because the configuration file contains credentials, store it outside the repository.
Execution proceeds in the order `[CSA] 対局待機中...` → `対局情報受信` → `対局開始` → `対局 #1 結果`.
By default, CSA / SFEN files are saved to `./records/` and JSONL files to `./records/jsonl/`.
Press Ctrl-C to abort waiting or a game. For continuous play in normal operation, set `--max-games 0`.

## Configuration

Settings are managed via a TOML configuration file. The [annotated configuration example](../crates/rshogi-csa-client/examples/csa_client.toml.example) supports both TCP and WebSocket transports.

### Configuration Precedence

CLI options > environment variables > `--target` preset > TOML configuration file > default values.
`--target` configures the server endpoint, login ID, Origin, and floodgate mode.

### CLI Options

You can partially override values from the configuration file:

```bash
cargo run -p rshogi-csa-client --release -- config.toml \
  --id my_engine \
  --max-games 10 \
  --ponder true \
  --hash 2048 \
  --options "Threads=8,EvalFile=/path/to/nn.bin"
```

All CLI options are listed below. `—` means the CLI does not override the value and follows the precedence order above.
The configuration file path can be omitted, but a login ID and engine path are required.

| Option | Default | Description |
|---|---|---|
| `--target staging\|production` | — | Connection preset for the bundled Workers environment |
| `--room-id ID` | — | ID for direct room connection. Required when using `--target` (not needed for the lobby) |
| `--handle NAME` | — | Handle for `--target` / `--lobby` |
| `--color black\|white` | — | Side to play (sente or gote) for `--target` / `--lobby` |
| `--lobby` | `false` | Wait for automatic matchmaking at `/ws/lobby` |
| `--game-name NAME` | — | Clock preset name. Required when using `--target` / `--lobby` |
| `--host HOST` | `wdoor.c.u-tokyo.ac.jp` | TCP hostname or WebSocket URL |
| `--port PORT` | `4081` | TCP port. For WebSocket, the port from the URL is used |
| `--id ID` | — | CSA login ID |
| `--password PASSWORD` | — | Password. With `--target`, defaults to `anything` if empty |
| `--engine PATH` | — | Path to the USI engine |
| `--hash MB` | — | Override the engine's `USI_Hash` |
| `--ponder [true\|false]` | `true` | Pondering. Passing the flag without a value also sets `true` |
| `--floodgate [true\|false]` | `true` | Send evaluation score and PV comments. Omitting the value also sets `true` |
| `--ws-origin ORIGIN` | — | WebSocket Origin. Omitted for normal native connections |
| `--keep-alive SEC` | `30` | Interval for CSA blank lines / lobby `LOBBY_PONG`. 0 disables periodic sending; positive values must be at least 30 |
| `--margin-msec MS` | `1500` | Communication margin subtracted from your own thinking time budget |
| `--max-games N` | `0` | Maximum number of games. 0 means unlimited |
| `--log-level LEVEL` | `info` | `error` / `warn` / `info` / `debug` / `trace` |
| `--record-dir DIR` | `./records` | Output directory for CSA / SFEN files and default parent directory for JSONL output |
| `--jsonl-out DIR` | — | Override only the JSONL output directory (default is `record.dir/jsonl/`) |
| `--options K=V,K=V,...` | — | USI options. For duplicate keys, this takes precedence over `--hash` |
| `--engine-stderr-passthrough` | `false` | Also emit engine stderr to info logs |
| `--no-engine-stderr-passthrough` | — | Disable the setting above. If both flags are specified, the last one wins |
| `-h`, `--help` | — | Display help |

The default values in the table apply when no TOML configuration, environment variable, or preset is provided.
`--engine-stderr-passthrough=false` is not accepted.

### Environment Variables

`CSA_HOST`, `CSA_PORT`, `CSA_ID`, and `CSA_PASSWORD` are supported.
This is useful when you do not want to write passwords into the configuration file in shell scripts.

## Main Configuration Items

### `[server]` — Server Connection

```toml
[server]
host = "wdoor.c.u-tokyo.ac.jp"  # floodgate
port = 4081
id = "rshogi_v1"
password = "floodgate-300-10F,your_trip"  # floodgate uses the <game_name>,<trip> format (described later)
floodgate = true  # Send evaluation score and PV comments
```

The scheme of `host` determines the transport: a hostname / `tcp://hostname` with a separately configured `port` uses TCP,
while `ws://...` / `wss://...` uses WebSocket (Cloudflare Workers edition; `port` is ignored).
For connecting to the Workers edition, see
[Playing on Cloudflare Workers (WebSocket)](#playing-on-cloudflare-workers-websocket).

#### `[server.keepalive]` — Liveness Check and Disconnect Detection

```toml
[server.keepalive]
tcp = true                # SO_KEEPALIVE
ping_interval_sec = 30    # Interval for sending CSA blank lines / LOBBY_PONG. 0 disables periodic sending; positive values must be at least 30
unacked_timeout_sec = 60  # Treat connection as dropped after 60 seconds without acknowledgment of sent data. 0 uses OS default; positive values must be at least 10
```

When a disconnect occurs because packets are dropped along the path (without the peer returning an RST), sending keep-alive blank lines
continues to succeed by entering the kernel's send buffer. If `unacked_timeout_sec` is 0, the disconnect goes unnoticed until the kernel gives up
retransmitting (about 15 minutes with Linux's default `tcp_retries2=15`). `unacked_timeout_sec` sets
Linux's `TCP_USER_TIMEOUT` on connections for both TCP and WebSocket transports, causing reads and writes to fail with an error once
unacknowledged data exceeds this many seconds. Because this setting does not initiate transmissions on its own, a disconnect is detected
`unacked_timeout_sec` seconds after something is sent following the outage. During the opponent's turn or while waiting for a game, blank lines are sent
every `ping_interval_sec` seconds, so detection takes at most roughly `ping_interval_sec + unacked_timeout_sec` seconds from the outage.
On your own turn, no blank lines are sent while the engine is searching, so detection takes `unacked_timeout_sec` seconds after sending a move.
When `ping_interval_sec = 0`, the disconnect is not noticed until a move or other data is next sent (unless an SO_KEEPALIVE probe from `tcp = true`
fails first, though probes begin after 2 hours of inactivity by OS default). Brief outages recover transparently via TCP retransmission.
This is not set on platforms other than Linux.

### `[engine]` — USI Engine

```toml
[engine]
path = "./target/release/rshogi-usi"
startup_timeout_sec = 30

[engine.options]
USI_Hash = 1024
Threads = 4
```

You can specify any option supported by the USI engine under `[engine.options]`.

### Changing Options During Consecutive Games

When launched with a configuration file specified, the client checks the file's
modification time and size between games (before the next connection and LOGIN), and reloads `[engine.options]` if any change is detected.
Only added or modified values are sent via `setoption`, and the client waits for readiness via
`isready` / `readyok` before the next connection and LOGIN. Because it connects after opening book loading and similar initialization finish,
initializing the changed settings does not eat into the main time for the first move of the next game.
Waiting for readiness after a reload uses `engine.startup_timeout_sec` (the value loaded at startup)
as an overall time limit rather than per response line. If opening book loading exceeds this limit,
increase `engine.startup_timeout_sec` and restart the client.
For example, changing `BookFile` switches to a different opening book starting with the next game. Because reloading does not happen during a game or while waiting for matchmaking,
edits made during that time take effect after the current game ends.
Writing to a temporary file and then replacing the target file avoids reading incomplete contents while editing.

No manual restart of the client or engine is needed, and no extra re-login is performed to apply changes.
The normal per-game LOGOUT / LOGIN continues as usual. When `restart_engine_every_game = true`
is set, the new options are also used for the next game.
Overrides via `--hash` / `--options` continue to take precedence after reloading, and enabling engine Ponder via `game.ponder = true`
also takes precedence just as at startup.

Only `[engine.options]` is reloaded. Changes to `[server]`, `[game]`, `engine.path`, and similar settings
require a restart. Because USI has no standard command to reset options to their default values, removing an existing key is not applied
and the entire reload is skipped. To revert an option, specify its value explicitly.
If the client cannot parse or read the TOML file, or encounters array/table/datetime values or names or values containing newlines,
it emits a warning, keeps the previous settings, and retries at the next break between games. Even if array/table/datetime values were already present at startup,
reloads are not applied until they are changed to strings, numbers, or booleans. On send failure or readiness-wait failure/timeout, the engine is restarted
with the previous settings before retrying.

### `[time]` — Time Management

```toml
[time]
margin_msec = 1500  # Safety margin accounting for network latency
```

This margin is subtracted from `byoyomi` on byoyomi clocks, and from the side to move's `btime` / `wtime` on increment and sudden-death (no byoyomi or increment) clocks,
before being passed to the engine. The opponent's remaining time is not reduced. This is a communication margin to ensure bestmove
arrives before the server's deadline; for games over a network, configure it according to latency.

> **Watch out for double-counting with the engine's own delay buffer.** When a USI engine such as rshogi-usi has
> `NetworkDelay` / `NetworkDelay2`, the engine also reserves a similar buffer internally, so it **stacks** with
> `margin_msec` (for example, 10s byoyomi + `margin_msec=1500` + engine
> `NetworkDelay=120` leaves roughly 8.4s of effective thinking time). When pairing with rshogi-usi, reduce one of them to
> avoid double-counting. Conversely, for engines without their own delay buffer, `margin_msec` is the only
> safety net, so do not set it to `0`.

### `[game]` — Game Settings

```toml
[game]
max_games = 0       # 0 = unlimited consecutive games
ponder = true       # Pondering during the opponent's turn
restart_engine_every_game = false  # Mitigation for memory leaks
```

On connection failure, the wait time increases exponentially starting from `[retry] initial_delay_sec = 10`,
capped at `max_delay_sec = 900`. If the server's `retry_after` is longer, the client waits for that duration instead.
The default values for `[log]` are `level = "info"`, `dir = "./logs"`, and `stdout = true`.
The log level is configured via TOML or `--log-level`.

For game record and JSONL storage settings and recording upon reconnection, see the [Record Reference](csa-client-records.en.md).

## Usage Examples

### Continuous play on floodgate

For a configuration example containing all fields for production operation, copy **[docs/examples/csa-client-floodgate.toml.example](examples/csa-client-floodgate.en.toml.example)** (place it outside the OSS repo, such as `~/floodgate/active.toml`, and replace the name, trip, and paths with your own values; do not place it inside the repo because it contains credentials). Example wrapper scripts that turn daily operations (spectating, aggregating results, and rebuilding) into single commands are in [docs/examples/floodgate/](examples/floodgate/README.en.md). The key part is the connection settings:

```toml
[server]
host = "wdoor.c.u-tokyo.ac.jp"
port = 4081
id = "YourEngineName"
password = "floodgate-300-10F,your-secret-trip"  # <game_name>,<trip> (required; see below)
floodgate = true

[game]
max_games = 0
ponder = true
```

```bash
# Run in the background
nohup cargo run -p rshogi-csa-client --release -- config.toml > csa.log 2>&1 &
```

Press Ctrl-C (SIGINT) to abort waiting or the current game and exit.

> **Select the floodgate pool via `password`.** On floodgate, you choose the game conditions (game_name = time control preset) to join by setting the `password` field in the **`<game_name>,<trip>`** format (official page: `https://wdoor.c.u-tokyo.ac.jp/shogi/`). Because `csa_client` does not send `%%GAME` and instead waits for `Game_Summary` from the server, **if `password` does not include a game_name, LOGIN succeeds but you will not enter any pool, bypassing the :00/:30 hourly pairings so a game will never start.** Check the official page for current `<game_name>` values (at the time of writing, `floodgate-300-10F` = 300 seconds main time + 10 seconds per move Fischer increment). `<trip>` is an arbitrary string, but since it is the identifier used to associate your rating, keep it fixed along with `id` for the same engine (changing it treats you as a separate identity and your rating will not carry over). The login name is arbitrary and requires no prior registration. Main time itself is delivered by the server in `Game_Summary`, so do not write it in the config.

### Playing on a self-hosted LAN server (`rshogi-csa-server-tcp`)

By running `rshogi-csa-server-tcp`, the TCP game server included in this repository, you can have multiple engines play games over CSA-over-TCP. See [`csa-server/tcp-server.md`](csa-server/tcp-server.md) for details on startup and configuration.

Server side (minimal setup). Register the handles and passwords of the players in `players.toml`:

```toml
# players.toml
[players.alice]
password = "alicepw"

[players.bob]
password = "bobpw"
```

```bash
cargo run -p rshogi-csa-server-tcp --release -- \
  --bind 0.0.0.0:4081 --kifu-dir ./kifu --players ./players.toml
# Default is 600 seconds countdown + 10 seconds byoyomi (change with --clock-kind / --total-time-sec / --byoyomi-sec)
```

Connect with two client machines (or two processes). The LOGIN id uses the `<handle>+<game_name>+<color>` format, and `password` is the value from `players.toml`. Clients are matched by the **same `<game_name>` + opposite `<color>`**:

```toml
# Sente side
[server]
host = "192.168.1.100"   # Server IP
port = 4081
id = "alice+casual-600-10+black"   # <handle>+<game_name>+<color>
password = "alicepw"
floodgate = false
```

```toml
# Gote side
[server]
host = "192.168.1.100"
port = 4081
id = "bob+casual-600-10+white"
password = "bobpw"
floodgate = false
```

`<game_name>` (e.g., `casual-600-10`) is the matching pool name. Unless `--clock-presets-toml` is passed, any name can be used, and the server's global clock applies to all game_name pools.

> You can also use the same `csa_client` to connect to external CSA servers such as floodgate (`wdoor.c.u-tokyo.ac.jp`) or Ruby [shogi-server](https://github.com/TadaoYamaoka/shogi-server) (in that case, follow each server's LOGIN conventions; for floodgate, see the example at the beginning of this document).

## Playing on Cloudflare Workers (WebSocket)

rshogi also has a Cloudflare Workers version of its game server, which connects over **WebSocket** instead of raw TCP. Because `csa_client` automatically detects the transport from the scheme of `[server] host`, specifying `wss://` switches to a WebSocket connection with no additional configuration (the TLS provider for `wss://` is registered automatically when the binary starts).

| transport | How to specify host |
|---|---|
| TCP (floodgate / shogi-server) | `host = "wdoor.c.u-tokyo.ac.jp"` + `port` |
| WebSocket (Workers) | `host = "wss://<host>/ws/<room_id>"` (`port` is ignored) |

### LOGIN and matching

The Workers version of GameRoom requires the LOGIN ID in a 3-part **`<handle>+<game_name>+<color>`** format (separated by `+`).

| Part | Meaning |
|---|---|
| `<handle>` | Display name (arbitrary string) |
| `<game_name>` | **Clock preset name**. Specify a name registered in `CLOCK_PRESETS` on the server |
| `<color>` | `black` (sente) / `white` (gote) |

`password` is a **required token** for LOGIN, but can be any arbitrary string (it cannot be omitted; it is only verified if the corresponding handle is registered in `WORKERS_HANDLE_AUTH`, and is otherwise not used for authentication). There are two matching modes:

- **Direct room** `/ws/<room_id>`: A game starts when two players connect with the **same room_id and opposite color**. `room_id` must be 1–128 characters consisting of ASCII alphanumerics, `-`, and `_`.
- **Lobby** `/ws/lobby` (`--lobby`): Sends `LOGIN_LOBBY` → the server finds an opponent and sends a `MATCHED` notification → automatically connects to the assigned room. Only players with the **same `<game_name>`** are matched.

> **Sente and gote (`<color>`) must be opposite to each other.** Because the server does not assign colors automatically or randomly, both players must explicitly specify `black` / `white` and choose **opposite colors** to be matched (in both direct rooms and the lobby). Even with the same `room_id` / `game_name`, a game will not start if both players choose the same color. Automatic side assignment ("either side") is not supported.

`<game_name>` values available on the public instance (example clock presets):

| game_name | Clock |
|---|---|
| `floodgate-600-10` | 10 min + 10 sec byoyomi (Floodgate-compatible) |
| `byoyomi-120-5` | 2 min + 5 sec byoyomi |
| `byoyomi-msec-10-100` | 10 sec + 0.1 sec byoyomi (for fast smoke tests) |

### Joining the public instance

Public game server endpoint:

```
wss://rshogi-csa-server.sh11235.com/ws/<room_id>
```

TOML example (the opponent connects to the same room as `white`):

```toml
[server]
host = "wss://rshogi-csa-server.sh11235.com/ws/myroom-001"
id = "alice+floodgate-600-10+black"   # <handle>+<game_name>+<color>
password = "anything"
floodgate = true

[engine]
path = "./target/release/rshogi-usi"

[engine.options]
Threads = 4
EvalFile = "/path/to/nn.bin"
```

```bash
cargo run -p rshogi-csa-client --release -- my_config.toml
```

You can also connect to the same server using the built-in binary preset `--target production` (no URL required):

```bash
cargo run -p rshogi-csa-client --release -- \
  --target production \
  --room-id myroom-001 --handle alice --color black \
  --game-name floodgate-600-10 \
  --engine ./target/release/rshogi-usi \
  --options "Threads=4,EvalFile=/path/to/nn.bin"
```

Automatic lobby matching (play consecutive games against opponents with the same `--game-name`):

```bash
cargo run -p rshogi-csa-client --release -- \
  --target production --lobby \
  --handle alice --color black --game-name floodgate-600-10 \
  --max-games 0 \
  --engine ./target/release/rshogi-usi \
  --options "Threads=4,EvalFile=/path/to/nn.bin"
```

In lobby mode, `--handle`, `--color`, and `--game-name` are required, and `--room-id` is not needed. `game_name` must be 1–32 characters consisting of ASCII alphanumerics, `-`, and `_`, and in the bundled environment you specify a registered clock preset. There is no 60-second limit on waiting for an opponent. Registration is kept alive by sending `LOBBY_PONG` at the `--keep-alive` interval and also responding to `LOBBY_PING`. Setting it to 0 disables periodic sending, so registration may expire if the server TTL is exceeded. After `LOGIN_LOBBY:expired` or a connection failure, the client backs off and re-registers. Although the server protocol for private games includes `free`, `--color` in this CLI only accepts `black` / `white`. For inviting and joining private games, see the [Protocol Reference](csa-server/protocol-reference.en.md#921-workers-private-games).

> Because `csa_client` connects over a native path (without an `Origin` header), **do not specify** `ws_origin`. The public instance's `WS_ALLOWED_ORIGINS` is an allowlist for browser-based clients, and setting `ws_origin` to a value outside the allowlist will be rejected with `403`.

### Connecting to your own Worker

If you deployed `rshogi-csa-server-workers` yourself, specify its URL via `--host` (or in TOML). Do not use `--target`, as it is hardcoded to this repository's single-account URL.

```toml
[server]
host = "wss://<your-worker>/ws/myroom-001"   # /ws/<room_id>
id = "alice+floodgate-600-10+black"           # <handle>+<game_name>+<color>
password = "anything"
floodgate = true
# Only when the Worker's WS_ALLOWED_ORIGINS is non-empty and connecting via a browser path:
# ws_origin = "https://<origin registered in allowlist>"
```

See [`csa-server/clock_defaults.md`](csa-server/clock_defaults.md) and [`csa-server/deployment.md`](csa-server/deployment.md) for server-side clock configuration (`CLOCK_KIND` / `CLOCK_PRESETS`) and deployment procedures. On a Worker with `CLOCK_PRESETS = "[]"` (no presets registered), `<game_name>` is arbitrary and the global default clock applies to all game_name pools. For spectating and the live game API, see [`csa-server/viewer_access_control.md`](csa-server/viewer_access_control.md).

## CSA 1.2.1 and Pre-Tournament Checklist

- `REJECT:<game_id>` is treated as a game not established; the client does not send a resignation or logout and waits for the next `Game_Summary` on the same connection. Unestablished games are not counted toward the game count.
- There is no time limit when waiting for `START` after `AGREE`. The client continues sending keep-alives as configured and checking for stop requests. If the game ID does not match the notified ID, the client exits with a protocol error. If already stopped, it exits without sending AGREE, and when Game_ID is omitted, it saves the finalized ID from START to the game record and the reconnection summary.
- Ctrl-C is a request to abort waiting or the current game, not a request to wait until the game finishes. Stopping after AGREE does not cancel game establishment on the server side.
- The progress API's `GameSummary` fires for each game candidate. After REJECT, it is replaced by the next candidate, and establishment is finalized on `GameStarted`. If the server finalizes the ID in START, `GameSummary` containing the finalized ID is emitted again immediately before `GameStarted`.
- Both common and sente/gote-specific `Time_Unit` values (`sec` / `min` / `msec`, positive integer multiples) are applied to the starting move sequence, echoes of own moves, and clock updates for opponent moves. Times are passed to USI in milliseconds.
- Existing `time_sec` in CSA game records and progress notifications is converted to seconds with sub-second fractions truncated. Clock calculations and JSONL `elapsed_ms` for the starting move sequence and opponent moves retain millisecond precision.
- For entering king, `CSARule27` is configured from the server's `Declaration:Jishogi 1.1`. However, explicitly specified engine options take precedence, so do not specify a different rule in your tournament configuration.

Specification: [CSA Server Protocol ver.1.2.1](https://www.computer-shogi.org/protocol/tcp_ip_server_121.html)

## Game Records, JSONL, and Output

For save settings, live spectating, game record continuation after reconnection, and output formats, see the [Records Reference](csa-client-records.en.md).

For the evaluation score, only the last primary info line (`multipv` omitted or `multipv 1`) that contains both a score and a PV on the same line is used.
If a subsequent primary line contains only a score or only a PV, it is not adopted. Values such as depth, nodes, and time are also taken exclusively from the adopted line.
The client verifies that the first move of the PV matches the played move and that all moves are legal from the position before the actual played move.
If a PV is also completely legal from the position before the opponent's immediately preceding move, no evaluation score is attached because it cannot be determined which position the principal variation belongs to.
This additional check is skipped at the start of a game when the opponent has not yet moved. If the previous position is unknown (such as after a reconnection without history), no evaluation score is attached for a PV starting with a drop.
Tokens that cannot be parsed as moves (`win`, `resign`, `rep_draw`, etc.) and anything following them are truncated, and the remaining one or more moves are checked.
If any parsed move in the PV is illegal, omit the whole PV along with its evaluation score.
Engines that do not output a principal variation or that return a move different from the last primary principal variation will not have an evaluation score attached.

### Recording Game-End Reasons

Moved to the [Game-End Reasons and CSA / JSONL Mapping Table](csa-client-records.en.md#recording-end-of-game-reasons).
