<!-- i18n-source: 27665d1b613a116859aebf6132d70342abc859f2 -->
[日本語](csa-client.md) | [English](csa-client.en.md) | **简体中文** | [繁體中文](csa-client.zh-TW.md)

# CSA 对局客户端 (`csa_client`)

通过 CLI 将 USI 引擎连接到 CSA 协议对局服务器（如 floodgate 等）的工具。
无需通过将棋所等 GUI，即可在后台进行连续对局。

## 快速开始

```bash
# 1. 准备配置文件（复制示例文件并编辑）
cp crates/rshogi-csa-client/examples/csa_client.toml.example ~/csa-client.toml
# → 修改 server.host, server.id, server.password, engine.path

# 2. 运行
cargo run -p rshogi-csa-client --release -- ~/csa-client.toml --max-games 1
```

由于配置文件包含认证信息，请将其保存在仓库外部。
运行过程会按 `[CSA] 対局待機中...` → `対局情報受信` → `対局開始` → `対局 #1 結果` 的顺序推进。
默认情况下，CSA / SFEN 保存在 `./records/` 中，JSONL 保存在 `./records/jsonl/` 中。
按 Ctrl-C 可中止等待或对局。常规运行中如需连续对局，请指定 `--max-games 0`。

## 配置

使用 TOML 配置文件进行管理。[带注释的配置示例](../crates/rshogi-csa-client/examples/csa_client.toml.example)同时支持 TCP 和 WebSocket 两种连接方式。

### 配置优先级

CLI 选项 > 环境变量 > `--target` 预设 > TOML 配置文件 > 默认值。
`--target` 用于配置连接目标、登录 ID、Origin 以及 floodgate 模式。

### CLI 选项

可以覆盖配置文件中的部分设置：

```bash
cargo run -p rshogi-csa-client --release -- config.toml \
  --id my_engine \
  --max-games 10 \
  --ponder true \
  --hash 2048 \
  --options "Threads=8,EvalFile=/path/to/nn.bin"
```

以下列出全部 CLI 选项。`—` 表示不通过 CLI 覆盖该项，而是遵循上述优先级。
配置文件路径可以省略，但必须提供登录 ID 和引擎路径。

| 选项 | 省略时的值 | 说明 |
|---|---|---|
| `--target staging\|production` | — | 内置 Workers 环境的连接预设 |
| `--room-id ID` | — | 直接连接房间时的房间 ID。使用 `--target` 时必填（大厅模式下无需填写） |
| `--handle NAME` | — | 使用 `--target` / `--lobby` 时的昵称 |
| `--color black\|white` | — | 使用 `--target` / `--lobby` 时的行棋方 |
| `--lobby` | `false` | 在 `/ws/lobby` 等待自动匹配 |
| `--game-name NAME` | — | 计时预设名称。使用 `--target` / `--lobby` 时必填 |
| `--host HOST` | `wdoor.c.u-tokyo.ac.jp` | TCP 主机名或 WebSocket URL |
| `--port PORT` | `4081` | TCP 端口。使用 WebSocket 时以 URL 中的端口为准 |
| `--id ID` | — | CSA 登录 ID |
| `--password PASSWORD` | — | 密码。使用 `--target` 时若为空则自动补全为 `anything` |
| `--engine PATH` | — | USI 引擎路径 |
| `--hash MB` | — | 覆盖引擎的 `USI_Hash` |
| `--ponder [true\|false]` | `true` | 在对手回合预先搜索。仅指定该选项而省略值时同样为 `true` |
| `--floodgate [true\|false]` | `true` | 发送评估值与 PV 注释。省略值时同样为 `true` |
| `--ws-origin ORIGIN` | — | WebSocket 的 Origin。普通原生连接时省略此项 |
| `--keep-alive SEC` | `30` | CSA 空行 / 大厅 `LOBBY_PONG` 的发送间隔。0 表示不进行周期性发送，正值须为 30 及以上 |
| `--margin-msec MS` | `1500` | 从己方可用思考时间中扣除的通信余量 |
| `--max-games N` | `0` | 最大对局数。0 表示无限制 |
| `--log-level LEVEL` | `info` | `error` / `warn` / `info` / `debug` / `trace` |
| `--record-dir DIR` | `./records` | CSA / SFEN 的保存目录，以及默认 JSONL 保存目录的上级目录 |
| `--jsonl-out DIR` | — | 仅覆盖 JSONL 的保存目录（默认为 `record.dir/jsonl/`） |
| `--options K=V,K=V,...` | — | USI 选项。存在同名键时优先于 `--hash` |
| `--engine-stderr-passthrough` | `false` | 将引擎的 stderr 同时输出到 info 日志 |
| `--no-engine-stderr-passthrough` | — | 禁用上述设置。同时指定两个选项时以最后指定的为准 |
| `-h`, `--help` | — | 显示帮助信息 |

表中的默认值是指未设置 TOML、环境变量及预设时的取值。
不支持 `--engine-stderr-passthrough=false` 这种写法。

### 环境变量

可使用 `CSA_HOST`、`CSA_PORT`、`CSA_ID`、`CSA_PASSWORD`。
在使用 Shell 脚本且不希望将密码写入配置文件时非常方便。

## 主要配置项

### `[server]` — 连接目标

```toml
[server]
host = "wdoor.c.u-tokyo.ac.jp"  # floodgate
port = 4081
id = "rshogi_v1"
password = "floodgate-300-10F,your_trip"  # floodgate 为 <game_name>,<trip> 格式（详见下文）
floodgate = true  # 发送评估值与 PV 注释
```

传输协议由 `host` 的 scheme 决定：填写主机名或 `tcp://主机名` 时，配合单独配置的 `port` 使用 TCP；
填写 `ws://...` 或 `wss://...` 时，使用 WebSocket（Cloudflare Workers 版，忽略 `port`）。
连接到 Workers 版的方法请参阅
[使用 Cloudflare Workers (WebSocket) 对局](#在-cloudflare-workers-websocket-上对局)。

#### `[server.keepalive]` — 存活检测与断线检测

```toml
[server.keepalive]
tcp = true                # SO_KEEPALIVE
ping_interval_sec = 30    # CSA 空行 / LOBBY_PONG 的发送间隔。0 表示不进行周期性发送，正值须为 30 及以上
unacked_timeout_sec = 60  # 已发送数据在 60 秒内未收到 确认应答则视为断开连接。0 表示使用操作系统默认值，正值须为 10 及以上
```

当发生数据包在传输途中被丢弃的断线情况时（对方不会返回 RST），发送的 keep-alive 空行只会不断写入内核发送缓冲区并持续返回成功。如果 `unacked_timeout_sec` 为 0，则在内核放弃重传之前（Linux 默认 `tcp_retries2=15`，约为 15 分钟）都无法检测到断线。`unacked_timeout_sec` 会为 TCP 和 WebSocket 两种连接均设置 Linux 的 `TCP_USER_TIMEOUT`，当未收到确认应答的持续时间超过该秒数时，会使读写操作返回错误。该设置本身不会主动发送数据，因此只有在断线后实际发送了数据、且再经过 `unacked_timeout_sec` 秒后，才会检测到断线。在轮到对手走棋或等待对局期间，每隔 `ping_interval_sec` 秒会发送一次空行，因此从断线到检测到断线最长约为 `ping_interval_sec + unacked_timeout_sec` 秒。在轮到己方走棋且引擎正在思考期间不会发送空行，因此会在发送着法并经过 `unacked_timeout_sec` 秒后才检测到断线。当 `ping_interval_sec = 0` 时，要等到下次发送着法等数据时才会检测到断线（若启用了 `tcp = true` 且 SO_KEEPALIVE 探测先行失败，则会在探测失败时检测到，但按操作系统默认值，探测需在无通信 2 小时后才会开始）。网络短暂中断时会通过 TCP 重传自行恢复。非 Linux 系统不会应用此项设置。

### `[engine]` — USI 引擎

```toml
[engine]
path = "./target/release/rshogi-usi"
startup_timeout_sec = 30

[engine.options]
USI_Hash = 1024
Threads = 4
```

在 `[engine.options]` 中可以填写 USI 引擎支持的任意选项。

### 连续对局中修改选项

指定配置文件启动时，客户端会在两局之间（下一次连接和 LOGIN 之前）检查配置文件的修改时间和大小，若有变更则重新读取 `[engine.options]`。客户端仅通过 `setoption` 发送新增或修改的选项值，并在下一次连接和 LOGIN 之前通过 `isready` / `readyok` 等待引擎准备就绪。由于是在开局库加载等操作完成后才建立连接，修改后配置的初始化耗时不会占用下一局首手的基本用时。重新读取后的就绪等待以 `engine.startup_timeout_sec`（启动时读取的值）作为整体上限，而非按单行响应计时。如果开局库加载耗时超过该上限，请调大 `engine.startup_timeout_sec` 并重启客户端。例如修改 `BookFile` 后，下一局就会改用新的开局库。对局期间或等待匹配期间不会重新读取，在此期间进行的修改会在当前对局结束后生效。建议先写入临时文件再替换原文件，以免读取到尚未写完的中间内容。

无需手动重启客户端或引擎，也不会为了使变更生效而额外执行重新登录。原有的每局 LOGOUT / LOGIN 流程仍照常执行。即使设置了 `restart_engine_every_game = true`，下一局同样会应用新选项。通过 `--hash` / `--options` 覆盖的选项在重新读取后依然优先，由 `game.ponder = true` 启用的引擎 Ponder 设置也与启动时一样保持优先。

重新读取的范围仅限 `[engine.options]`。对 `[server]`、`[game]`、`engine.path` 等配置的修改仍需重启。由于 USI 没有恢复默认值的通用命令，删除已有键不会生效，且会放弃本次整体重新读取。如需恢复原值，请显式填写该值。若出现 TOML 解析失败、文件读取失败、包含数组/表/日期时间类型的值，或名称/值中包含换行符的情况，同样会输出警告、保留旧配置，并在下一次对局间隙重试。即使在启动时配置中就包含数组/表/日期时间类型的值，在将其改为字符串、数值或布尔值之前，重新读取也不会生效。若发送失败，或等待引擎就绪时失败或超时，则会使用旧配置重启引擎后再重试。

### `[time]` — 时间管理

```toml
[time]
margin_msec = 1500  # 考虑通信延迟的安全余量
```

在读秒计时下会从 `byoyomi` 中扣除，在加秒或包干制（无读秒、无加秒）计时下会从行棋方的 `btime` / `wtime` 中扣除，再传给引擎。不会扣减对手的剩余时间。这是为确保 bestmove 在服务器时限前送达而预留的通信余量，跨网络对局时请根据实际延迟进行配置。

> **注意不要与引擎侧的延迟余量重复扣除。** 若 rshogi-usi 等 USI 引擎具有
> `NetworkDelay` / `NetworkDelay2`，引擎内部也会扣除同类余量，因此会与
> `margin_msec` **叠加**（读秒 10s + `margin_msec=1500` + 引擎
> `NetworkDelay=120` 时，实际可用思考时间约为 8.4s）。与 rshogi-usi 配合使用时，应调小其中一项以
> 避免重复扣除。另一方面，对于自身没有延迟余量的引擎，`margin_msec` 是唯一的
> 安全保障，请勿将其设为 `0`。

### `[game]` — 对局配置

```toml
[game]
max_games = 0       # 0 = 无限制连续对局
ponder = true       # 在对手回合预先搜索
restart_engine_every_game = false  # 缓解内存泄漏的影响
```

连接失败时，等待时间会从 `[retry] initial_delay_sec = 10` 起按指数增长，
上限为 `max_delay_sec = 900`。若服务器返回的 `retry_after` 更长，则按该时长等待。
`[log]` 的默认值为 `level = "info"`、`dir = "./logs"`、`stdout = true`。
日志级别可通过 TOML 或 `--log-level` 设置。

棋谱与 JSONL 的保存配置及重新连接时的记录方式，请参阅[记录参考](csa-client-records.zh-CN.md)。

## 使用示例

### 在 floodgate 进行连续对局

包含实际运行所需全部配置项的示例文件，可复制 **[docs/examples/csa-client-floodgate.toml.example](examples/csa-client-floodgate.zh-CN.toml.example)** 使用（例如放到 OSS 仓库之外的 `~/floodgate/active.toml`，并将名称、识别字符串（trip）和路径替换为自己的值；由于包含认证信息，请勿放在仓库内）。将日常运维（观战、战绩统计、重新构建）整合为单条命令的 wrapper 脚本示例位于 [docs/examples/floodgate/](examples/floodgate/README.zh-CN.md)。核心在于连接部分：

```toml
[server]
host = "wdoor.c.u-tokyo.ac.jp"
port = 4081
id = "YourEngineName"
password = "floodgate-300-10F,your-secret-trip"  # <game_name>,<trip>（必填，原因见下文）
floodgate = true

[game]
max_games = 0
ponder = true
```

```bash
# 后台运行
nohup cargo run -p rshogi-csa-client --release -- config.toml > csa.log 2>&1 &
```

按 Ctrl-C (SIGINT) 中止等待或对局并退出。

> **floodgate 的参赛对局池通过 `password` 选择。** 在 floodgate 中，通过在 `password` 字段中以 **`<game_name>,<trip>`** 格式填写想要参加的对局条件（game_name = 基本用时预设）来选择对局池（官方页面：`https://wdoor.c.u-tokyo.ac.jp/shogi/`）。由于 `csa_client` 不会发送 `%%GAME`，而是等待服务器的 `Game_Summary`，因此**如果 `password` 中没有 game_name，尽管 LOGIN 会成功，但客户端无法进入任何对局池，会错过每小时 :00 和 :30 的匹配，对局永远不会开始。** 当前可用的 `<game_name>` 请前往官方页面确认（撰写本文档时，`floodgate-300-10F` = 基本用时 300 秒 + 每手 10 秒加秒的 Fischer 计时）。`<trip>` 可以是任意字符串，但它是用于关联等级分的标识符，因此同一引擎应将其与 `id` 一同保持固定（一旦修改会被视为不同身份，等级分不会延续）。登录名可任意填写，无需预先注册。基本用时本身由服务器通过 `Game_Summary` 下发，因此无需写入配置文件。

### 在局域网内的自建服务器上对局（`rshogi-csa-server-tcp`）

搭建本仓库附带的 TCP 对局服务器 `rshogi-csa-server-tcp` 后，即可通过 CSA-over-TCP 让多个引擎进行对局。启动与配置的详细信息请参阅 [`csa-server/tcp-server.md`](csa-server/tcp-server.md)。

服务器端（最小配置）。在 `players.toml` 中注册参赛的 handle 和密码：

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
# 默认为 countdown 600 秒 + 10 秒读秒（可通过 --clock-kind / --total-time-sec / --byoyomi-sec 修改）
```

客户端使用 2 台机器（或 2 个进程）连接。LOGIN id 格式为 `<handle>+<game_name>+<color>`，`password` 填写 `players.toml` 中的值。通过**相同的 `<game_name>` + 相反的 `<color>`** 进行匹配：

```toml
# 先手方
[server]
host = "192.168.1.100"   # 服务器 IP
port = 4081
id = "alice+casual-600-10+black"   # <handle>+<game_name>+<color>
password = "alicepw"
floodgate = false
```

```toml
# 后手方
[server]
host = "192.168.1.100"
port = 4081
id = "bob+casual-600-10+white"
password = "bobpw"
floodgate = false
```

`<game_name>`（例如 `casual-600-10`）是用于匹配的对局池名称。只要未传入 `--clock-presets-toml`，即可使用任意名称，服务器的 global clock 将适用于所有 game_name。

> 也可以使用同一个 `csa_client` 连接到 floodgate（`wdoor.c.u-tokyo.ac.jp`）或 Ruby 的 [shogi-server](https://github.com/TadaoYamaoka/shogi-server) 等外部 CSA 服务器（此时请遵循各服务器的 LOGIN 规范；floodgate 请参见本文档开头的示例）。

## 在 Cloudflare Workers (WebSocket) 上对局

rshogi 的对局平台也提供 Cloudflare Workers 版本，该版本不使用原始 TCP，而是通过 **WebSocket** 连接。`csa_client` 会根据 `[server] host` 的 scheme 自动判断 transport，因此只要指定 `wss://`，无需额外配置即可通过 WebSocket 连接（`wss://` 的 TLS provider 会在二进制文件启动时自动注册）。

| transport | host 的写法 |
|---|---|
| TCP (floodgate / shogi-server) | `host = "wdoor.c.u-tokyo.ac.jp"` + `port` |
| WebSocket (Workers) | `host = "wss://<主机>/ws/<room_id>"`（忽略 `port`） |

### LOGIN 与匹配

Workers 版的 GameRoom 要求 LOGIN ID 采用 **`<handle>+<game_name>+<color>`** 的三段式格式（以 `+` 分隔）。

| 字段 | 含义 |
|---|---|
| `<handle>` | 显示名称（任意字符串） |
| `<game_name>` | **计时预设名称**。填写服务器端 `CLOCK_PRESETS` 中已注册的名称 |
| `<color>` | `black`（先手） / `white`（后手） |

`password` 是 LOGIN 的**必填 token**，但内容可为任意字符串（不可省略；仅当对应 handle 已在 `WORKERS_HANDLE_AUTH` 中注册时才会进行校验，否则不用于认证）。匹配有以下 2 种方式：

- **直连房间** `/ws/<room_id>`：两人以**相同的 room_id 和相反的 color** 连接即可开始对局。`room_id` 为 1~128 个字符的 ASCII 字母、数字、`-` 或 `_`。
- **大厅** `/ws/lobby`（`--lobby`）：发送 `LOGIN_LOBBY` → 服务器找到对手后返回 `MATCHED` 通知 → 自动连接到分配的房间。仅**相同的 `<game_name>` 之间**会相互匹配。

> **先手与后手（`<color>`）必须相反。** 由于服务器不会自动或随机分配 color，双方必须显式指定 `black` / `white` 且为**相反的 color** 才能匹配成功（直连房间和大厅均如此）。即使 `room_id` / `game_name` 相同，若两人选择了相同的 color，对局也无法成立。暂不支持自动分配先手或后手。

公开实例中可用的 `<game_name>`（计时预设示例）：

| game_name | 计时规则 |
|---|---|
| `floodgate-600-10` | 10 分钟 + 10 秒读秒（兼容 Floodgate） |
| `byoyomi-120-5` | 2 分钟 + 5 秒读秒 |
| `byoyomi-msec-10-100` | 10 秒 + 0.1 秒读秒（用于快速 smoke 测试） |

### 加入公开实例

公开对局平台的连接地址：

```
wss://rshogi-csa-server.sh11235.com/ws/<room_id>
```

TOML 配置示例（对手以 `white` 连接到同一房间）：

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

也可以使用二进制文件内置的预设 `--target production` 连接到同一服务器（无需指定 URL）：

```bash
cargo run -p rshogi-csa-client --release -- \
  --target production \
  --room-id myroom-001 --handle alice --color black \
  --game-name floodgate-600-10 \
  --engine ./target/release/rshogi-usi \
  --options "Threads=4,EvalFile=/path/to/nn.bin"
```

大厅自动匹配（与相同 `--game-name` 的对手依次对局）：

```bash
cargo run -p rshogi-csa-client --release -- \
  --target production --lobby \
  --handle alice --color black --game-name floodgate-600-10 \
  --max-games 0 \
  --engine ./target/release/rshogi-usi \
  --options "Threads=4,EvalFile=/path/to/nn.bin"
```

在大厅模式下需要指定 `--handle`、`--color` 和 `--game-name`，无需指定 `--room-id`。
`game_name` 为 1~32 个字符的 ASCII 字母、数字、`-` 或 `_`，在附带环境中需指定已注册的计时预设。
等待对手不设 60 秒上限。程序会按 `--keep-alive` 的间隔发送 `LOBBY_PONG` 以维持注册状态，并响应 `LOBBY_PING`。若设为 0 则会停止周期性发送，可能因超过服务器 TTL 而导致注册失效。
收到 `LOGIN_LOBBY:expired` 或连接失败后，会经过退避重试重新注册。
虽然私人对局的服务器协议支持 `free`，但本 CLI 的 `--color` 仅支持 `black` / `white`。
私人对局的邀请与加入请参阅[协议参考](csa-server/protocol-reference.zh-CN.md#921-workers-的私人对局)。

> 由于 `csa_client` 通过原生路径（不带 `Origin` 请求头）连接，请**不要指定** `ws_origin`。公开实例的 `WS_ALLOWED_ORIGINS` 是面向浏览器客户端的 allowlist，若将 `ws_origin` 指定为 allowlist 之外的值，会返回 `403` 拒绝连接。

### 连接到自建 Worker

如果你自行部署了 `rshogi-csa-server-workers`，请通过 `--host`（或 TOML）指定其 URL。`--target` 固定指向本仓库单一账号的 URL，因此不要使用。

```toml
[server]
host = "wss://<your-worker>/ws/myroom-001"   # /ws/<room_id>
id = "alice+floodgate-600-10+black"           # <handle>+<game_name>+<color>
password = "anything"
floodgate = true
# 仅当 Worker 的 WS_ALLOWED_ORIGINS 非空且通过浏览器路径连接时设置：
# ws_origin = "https://<已注册到 allowlist 的 origin>"
```

服务器端的计时配置（`CLOCK_KIND` / `CLOCK_PRESETS`）和部署步骤请参阅 [`csa-server/clock_defaults.md`](csa-server/clock_defaults.md) / [`csa-server/deployment.md`](csa-server/deployment.md)。在 `CLOCK_PRESETS = "[]"`（未注册预设）的 Worker 上，`<game_name>` 可任意指定，全局默认计时将适用于所有 game_name。观战与实时对局 API 请参阅 [`csa-server/viewer_access_control.md`](csa-server/viewer_access_control.md)。

## CSA 1.2.1 与赛前确认

- 将 `REJECT:<game_id>` 视为对局未成立，不发送认输或登出，在同一连接上继续等待下一个 `Game_Summary`。未成立的对局不计入对局数。
- 发送 `AGREE` 后等待 `START` 不设时间限制，期间继续按配置发送 keep-alive 并检查停止请求。如果对局 ID 与通知不一致，则因协议错误退出。若已处于停止状态，则不发送 AGREE 直接退出；省略 Game_ID 时，会将 START 中确定的 ID 保存到棋谱和用于重新连接的 summary 中。
- Ctrl-C 是中止等待与对局的请求，而非等待对局完成的请求。在 AGREE 之后停止不会取消服务器端已成立的对局。
- 进度 API 的 `GameSummary` 会针对每个对局候选触发。收到 REJECT 后替换为下一个候选，并在 `GameStarted` 时确认成立。如果服务器在 START 时才确定 ID，则会紧接在 `GameStarted` 之前再次发送包含已确定 ID 的 `GameSummary` 通知。
- 将通用及先手/后手各自的 `Time_Unit`（`sec` / `min` / `msec`，正整数倍）应用于起始走法序列、己方着法回显以及对手着法的计时更新。传给 USI 时使用毫秒。
- CSA 棋谱和进度通知中现有的 `time_sec` 会换算为秒并向下取整（舍去不足 1 秒的部分）。计时计算以及起始走法序列和对手着法的 JSONL `elapsed_ms` 保持毫秒精度。
- 入玉规则会根据服务器的 `Declaration:Jishogi 1.1` 设置为 `CSARule27`。但显式指定的引擎选项优先级更高，因此在比赛配置中请勿指定其他规则。

规范：[CSA 服务器协议 ver.1.2.1](https://www.computer-shogi.org/protocol/tcp_ip_server_121.html)

## 棋谱、JSONL 与输出

保存设置、实时观战、重新连接后的棋谱续写以及输出格式请参阅[记录参考](csa-client-records.zh-CN.md)。

评估值仅采用同一行中同时包含 score 和 PV 的最后一条主线 info（省略 `multipv` 或 `multipv 1`）。
如果之后出现仅含 score 或仅含 PV 的主线行，则不予采用。depth、nodes、time 等也仅使用所采用行中的值。
程序会检查 PV 的第一手与着法一致，且从实际走棋前的局面出发所有着法均合法。
如果某条 PV 从对手上一步走棋前的局面出发也全部合法，由于无法判断该主要变例对应哪一个局面，因此不附加评估值。
对局刚开始、对手尚未走棋时，会省略这项额外检查。若因无历史记录的重新连接等情况导致上一个局面未知，则对以打入开头的 PV 不附加评估值。
遇到无法解析为着法的词元（如 `win`、`resign`、`rep_draw` 等）时，会从该处起截断，并检查剩余的至少 1 手。
如果能解析为着法但中途存在非法着法，则不截断 PV，而是省略整条 PV 及其评估值。
对于不输出主要变例的引擎，或返回的着法与最后一条主线主要变例不同的引擎，不会附加评估值。

### 终局原因的记录

已移至[终局原因与 CSA / JSONL 对照表](csa-client-records.zh-CN.md#终局原因的记录)。
