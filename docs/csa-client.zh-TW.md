<!-- i18n-source: 27665d1b613a116859aebf6132d70342abc859f2 -->
[日本語](csa-client.md) | [English](csa-client.en.md) | [简体中文](csa-client.zh-CN.md) | **繁體中文**

# CSA 對局用戶端 (`csa_client`)

透過 CLI 將 USI 引擎連線至 CSA 協定對局伺服器（如 floodgate 等）的工具。
無須透過將棋所等 GUI，即可在背景執行連續對局。

## 快速入門

```bash
# 1. 準備設定檔（複製範例檔案並編輯）
cp crates/rshogi-csa-client/examples/csa_client.toml.example ~/csa-client.toml
# → 修改 server.host, server.id, server.password, engine.path

# 2. 執行
cargo run -p rshogi-csa-client --release -- ~/csa-client.toml --max-games 1
```

由於設定檔包含認證資訊，請存放在儲存庫之外。
執行時會依序顯示 `[CSA] 対局待機中...` → `対局情報受信` → `対局開始` → `対局 #1 結果`。
預設會將 CSA / SFEN 儲存至 `./records/`，並將 JSONL 儲存至 `./records/jsonl/`。
按下 Ctrl-C 可中止等待或對局。一般運作時若要進行連續對局，請指定 `--max-games 0`。

## 設定

透過 TOML 設定檔進行管理。[附註解的設定範例](../crates/rshogi-csa-client/examples/csa_client.toml.example)同時支援 TCP 與 WebSocket 兩種連線方式。

### 設定的優先順序

CLI 選項 > 環境變數 > `--target` 預設組態 > TOML 設定檔 > 預設值。
`--target` 會設定連線目標、登入 ID、Origin 與 floodgate 模式。

### CLI 選項

可覆寫設定檔中的部分設定值：

```bash
cargo run -p rshogi-csa-client --release -- config.toml \
  --id my_engine \
  --max-games 10 \
  --ponder true \
  --hash 2048 \
  --options "Threads=8,EvalFile=/path/to/nn.bin"
```

以下列出所有 CLI 選項。`—` 表示未透過 CLI 覆寫，改依上述優先順序決定。
設定檔路徑可以省略，但仍必須提供登入 ID 與引擎路徑。

| 選項 | 省略時的值 | 說明 |
|---|---|---|
| `--target staging\|production` | — | 隨附的 Workers 環境連線預設組態 |
| `--room-id ID` | — | 直接連線至房間時的 ID。使用 `--target` 時為必填（大廳模式下則不需要） |
| `--handle NAME` | — | `--target` / `--lobby` 的顯示名稱 |
| `--color black\|white` | — | 指定 `--target` / `--lobby` 的先手或後手 |
| `--lobby` | `false` | 在 `/ws/lobby` 等待自動配對 |
| `--game-name NAME` | — | 計時預設組態名稱。使用 `--target` / `--lobby` 時為必填 |
| `--host HOST` | `wdoor.c.u-tokyo.ac.jp` | TCP 主機名稱，或 WebSocket URL |
| `--port PORT` | `4081` | TCP 連接埠。使用 WebSocket 時改用 URL 中的連接埠 |
| `--id ID` | — | CSA 登入 ID |
| `--password PASSWORD` | — | 密碼。使用 `--target` 時若為空則自動補上 `anything` |
| `--engine PATH` | — | USI 引擎路徑 |
| `--hash MB` | — | 覆寫引擎的 `USI_Hash` |
| `--ponder [true\|false]` | `true` | 在對手回合預先搜尋。僅指定旗標而省略值時亦為 `true` |
| `--floodgate [true\|false]` | `true` | 傳送評估值與 PV 註解。省略值時亦為 `true` |
| `--ws-origin ORIGIN` | — | WebSocket 的 Origin。一般原生連線時省略此項 |
| `--keep-alive SEC` | `30` | CSA 空行 / 大廳 `LOBBY_PONG` 的傳送間隔。0 表示停用定期傳送，正值須為 30 以上 |
| `--margin-msec MS` | `1500` | 從我方思考時間預算中扣除的通訊緩衝時間 |
| `--max-games N` | `0` | 最大對局數。0 表示無限制 |
| `--log-level LEVEL` | `info` | `error` / `warn` / `info` / `debug` / `trace` |
| `--record-dir DIR` | `./records` | CSA / SFEN 儲存目錄，亦為預設 JSONL 儲存目錄的父目錄 |
| `--jsonl-out DIR` | — | 僅覆寫 JSONL 儲存目錄（預設為 `record.dir/jsonl/`） |
| `--options K=V,K=V,...` | — | USI 選項。鍵名相同時優先於 `--hash` |
| `--engine-stderr-passthrough` | `false` | 將引擎的 stderr 一併輸出至 info 日誌 |
| `--no-engine-stderr-passthrough` | — | 停用上述設定。同時指定兩個旗標時以最後指定者為準 |
| `-h`, `--help` | — | 顯示說明 |

上表中的預設值是指未設定 TOML、環境變數及預設組態時採用的值。
不支援 `--engine-stderr-passthrough=false` 的寫法。

### 環境變數

可使用 `CSA_HOST`、`CSA_PORT`、`CSA_ID`、`CSA_PASSWORD`。
在 Shell 指令碼中若不希望將密碼寫入設定檔，使用環境變數會相當方便。

## 主要設定項目

### `[server]` — 連線目標

```toml
[server]
host = "wdoor.c.u-tokyo.ac.jp"  # floodgate
port = 4081
id = "rshogi_v1"
password = "floodgate-300-10F,your_trip"  # floodgate 使用 <game_name>,<trip> 格式（詳見後文）
floodgate = true  # 傳送評估值與 PV 註解
```

傳輸協定（transport）由 `host` 的 scheme 決定：主機名稱 / `tcp://主機名稱` 搭配另行設定的 `port` 為 TCP，
`ws://...` / `wss://...` 則為 WebSocket（Cloudflare Workers 版，會忽略 `port`）。
連線至 Workers 版的方式請參閱
[使用 Cloudflare Workers (WebSocket) 對局](#使用-cloudflare-workers-websocket-對局)。

#### `[server.keepalive]` — 存活確認與斷線偵測

```toml
[server.keepalive]
tcp = true                # SO_KEEPALIVE
ping_interval_sec = 30    # CSA 空行 / LOBBY_PONG 的傳送間隔。0 表示停用定期傳送，正值須為 30 以上
unacked_timeout_sec = 60  # 已傳送資料若持續 60 秒未收到確認回應即視為斷線。0 為 OS 預設值，正值須為 10 以上
```

若斷線是因為封包在傳輸路徑中途遭丟棄（對方未回傳 RST），keep-alive 的空行仍會持續寫入
核心的傳送緩衝區並回傳成功。若 `unacked_timeout_sec` 為 0，則要等到核心放棄重傳為止
（在 Linux 預設的 `tcp_retries2=15` 下約需 15 分鐘）才會偵測到斷線。`unacked_timeout_sec` 會為
TCP 與 WebSocket 兩種連線方式設定 Linux 的 `TCP_USER_TIMEOUT`；一旦未收到確認回應的時間
超過此秒數，讀寫操作便會回傳錯誤。由於此設定本身不會主動發送資料，因此會在斷線後傳送
任意資料起算經過 `unacked_timeout_sec` 後才偵測到斷線。輪到對手下或等待對局時，
每隔 `ping_interval_sec` 會傳送一次空行，因此自斷線起最長約在 `ping_interval_sec + unacked_timeout_sec` 後偵測到。
輪到自己下且引擎正在思考期間不會傳送空行，因此會在送出棋步後經過 `unacked_timeout_sec` 才偵測到。
當 `ping_interval_sec = 0` 時，直到下一次傳送棋步等資料前都不會偵測到（若 `tcp = true` 的 SO_KEEPALIVE 探測
先失敗，則會在當時偵測到，但 OS 預設要無通訊 2 小時後才開始探測）。若是短暫的斷線，則會直接由 TCP 重傳自動恢復。
在 Linux 以外的平台不會套用此設定。

### `[engine]` — USI 引擎

```toml
[engine]
path = "./target/release/rshogi-usi"
startup_timeout_sec = 30

[engine.options]
USI_Hash = 1024
Threads = 4
```

`[engine.options]` 中可設定 USI 引擎所支援的任意選項。

### 連續對局中變更選項

若啟動時有指定設定檔，程式會在對局之間（下次連線與 LOGIN 之前）檢查檔案的
更新時間與大小，若有變更則重新讀取 `[engine.options]`。
只會透過 `setoption` 傳送新增或變更的選項值，並在下次連線與 LOGIN 之前
以 `isready` / `readyok` 等待準備完成。由於是在開局庫載入等作業結束後才進行連線，
因此設定變更後的初始化作業不會佔用到下一局第一手的基本時間。
重新讀取後等待引擎準備完成時，會將 `engine.startup_timeout_sec`（啟動時讀取的值）
作為整體上限，而非單一回應行的上限。若開局庫載入時間超過此上限，請調高
`engine.startup_timeout_sec` 並重新啟動用戶端。
例如修改 `BookFile` 後，從下一局起便會改用不同的開局庫。對局進行中或等待配對期間不會
重新讀取，因此這段期間的編輯會在目前對局結束後才套用。
建議先將檔案寫入暫存檔再進行替換，以避免讀到編輯中不完整的內容。

無須手動重新啟動用戶端與引擎，也不會為了套用變更而額外重新登入。
原本每局之間的 LOGOUT / LOGIN 流程會照常進行。即使在 `restart_engine_every_game = true`
的情況下，下一局同樣會使用新的選項。
透過 `--hash` / `--options` 進行的覆寫在重新讀取後依然優先，而由 `game.ponder = true`
啟用的引擎 Ponder 功能也與啟動時一樣維持優先。

重新讀取的範圍僅限 `[engine.options]`。若修改了 `[server]`、`[game]`、`engine.path` 等項目，
則必須重新啟動。由於 USI 沒有還原為預設值的通用指令，因此刪除既有鍵不會生效，
並會略過整次重新讀取。若想還原，請明確寫出原本的值。
若發生 TOML 解析失敗、讀取失敗、包含陣列／表格／日期時間型別的值，或是名稱／值含有換行符號，皆會發出警告
並維持舊設定，於下次對局之間再重試。若啟動時就已包含陣列／表格／日期時間型別的值，
在修正為字串、數值或布林值之前皆不會套用重新讀取。若發生傳送失敗，或等待準備完成時失敗／逾時，會先以舊設定
重新啟動引擎後再重試。

### `[time]` — 時間管理

```toml
[time]
margin_msec = 1500  # 考量通訊延遲的安全緩衝時間
```

在讀秒計時中會從 `byoyomi` 扣除，在加秒與固定總時限（無讀秒、無加秒）計時中，則會依輪到哪一方從對應的 `btime` / `wtime`
扣除後再傳給引擎。不會扣除對手的剩餘時間。這是為了確保 bestmove 能在伺服器期限前
送達的通訊緩衝時間，進行網路對局時請依延遲狀況適當設定。

> **注意避免與引擎端的延遲緩衝重複計算。** 當 rshogi-usi 等 USI 引擎具備
> `NetworkDelay` / `NetworkDelay2` 時，引擎內部也會預留同類型的緩衝時間，因此會與
> `margin_msec` **疊加**（若讀秒 10s + `margin_msec=1500` + 引擎
> `NetworkDelay=120`，實際思考時間約為 8.4s）。與 rshogi-usi 搭配使用時，請將其中一方調小以
> 避免重複計算。另一方面，對於沒有內建延遲緩衝機制的引擎而言，`margin_msec` 是唯一的
> 安全防線，請勿設為 `0`。

### `[game]` — 對局設定

```toml
[game]
max_games = 0       # 0 = 無限制連續對局
ponder = true       # 在對手回合預先搜尋
restart_engine_every_game = false  # 減輕記憶體洩漏的影響
```

連線失敗時，會從 `[retry] initial_delay_sec = 10` 開始以指數方式增加等待時間，
上限為 `max_delay_sec = 900`。若伺服器回傳的 `retry_after` 更長，則依該時間等待。
`[log]` 的預設值為 `level = "info"`、`dir = "./logs"`、`stdout = true`。
日誌等級可透過 TOML 或 `--log-level` 設定。

棋譜與 JSONL 的儲存設定及重新連線時的記錄方式，請參閱[紀錄參考](csa-client-records.zh-TW.md)。

## 使用範例

### 在 floodgate 進行連續對局

包含實際運作所需全部項目的設定範例，請複製 **[docs/examples/csa-client-floodgate.toml.example](examples/csa-client-floodgate.zh-TW.toml.example)**
來使用（請像 `~/floodgate/active.toml` 一樣放在 OSS repo 外部，並將名稱、識別字串（trip）與
路徑改為自己的值。由於包含驗證資訊，切勿放入 repo 內）。將日常維運
（觀戰、戰績統計、重新建置）整合為單一指令的 wrapper 腳本範例位於
[docs/examples/floodgate/](examples/floodgate/README.zh-TW.md)。重點在於連線部分：

```toml
[server]
host = "wdoor.c.u-tokyo.ac.jp"
port = 4081
id = "YourEngineName"
password = "floodgate-300-10F,your-secret-trip"  # <game_name>,<trip>（必填，原因見下文）
floodgate = true

[game]
max_games = 0
ponder = true
```

```bash
# 背景執行
nohup cargo run -p rshogi-csa-client --release -- config.toml > csa.log 2>&1 &
```

按 Ctrl-C (SIGINT) 即可中止等待或對局並結束程式。

> **floodgate 的參加對局池是透過 `password` 選擇。** 在 floodgate 中，需於 `password` 欄位以
> **`<game_name>,<trip>`** 格式填入欲參加的對局條件（game_name = 基本時間預設方案）來
> 選擇（官方：`https://wdoor.c.u-tokyo.ac.jp/shogi/`）。由於 `csa_client` 不會
> 傳送 `%%GAME`，而是等待伺服器的 `Game_Summary`，**若 `password` 中沒有 game_name，
> 雖然 LOGIN 會成功，但不會進入任何對局池，每小時 :00/:30 的配對都會直接錯過，導致
> 永遠不會開始對局。** 目前的 `<game_name>` 名稱請至官方頁面確認（撰寫本文時，
> `floodgate-300-10F` = 基本時間 300 秒 + 每手加秒 10 秒的 Fischer 制）。`<trip>` 雖可為任意
> 字串，但因為是綁定等級分的識別碼，同一個引擎請連同 `id` 一併固定使用
> （變更後會被視為不同對象，等級分無法延續）。登入名稱可任意填寫，無須事先註冊。基本時間
> 本身會由伺服器透過 `Game_Summary` 提供，因此不需要寫在設定檔中。

### 在 LAN 內的自架伺服器上對局（`rshogi-csa-server-tcp`）

只要架設本儲存庫隨附的 TCP 對局伺服器 `rshogi-csa-server-tcp`，即可透過 CSA-over-TCP 讓
多個引擎對局。啟動與設定的詳細說明請參閱
[`csa-server/tcp-server.md`](csa-server/tcp-server.md)。

伺服器端（最小設定）。將要對局的 handle 與密碼註冊至 `players.toml`：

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
# 預設為 countdown 600 秒 + 10 秒讀秒（可透過 --clock-kind / --total-time-sec / --byoyomi-sec 變更）
```

用戶端以 2 台機器（或 2 個行程）連線。LOGIN id 為
`<handle>+<game_name>+<color>` 格式，`password` 則為 `players.toml` 中的值。
透過**相同的 `<game_name>` + 相反的 `<color>`** 進行配對：

```toml
# 先手方
[server]
host = "192.168.1.100"   # 伺服器的 IP
port = 4081
id = "alice+casual-600-10+black"   # <handle>+<game_name>+<color>
password = "alicepw"
floodgate = false
```

```toml
# 後手方
[server]
host = "192.168.1.100"
port = 4081
id = "bob+casual-600-10+white"
password = "bobpw"
floodgate = false
```

`<game_name>`（例如 `casual-600-10`）為配對池名稱。只要未傳入 `--clock-presets-toml`，
即可指定任意名稱，伺服器的 global clock 會套用至所有 game_name。

> 同一個 `csa_client` 也能連線至 floodgate（`wdoor.c.u-tokyo.ac.jp`）或 Ruby [shogi-server](https://github.com/TadaoYamaoka/shogi-server)
> 等外部 CSA 伺服器（此時須遵循各伺服器的 LOGIN 規範；
> floodgate 請參閱本文件開頭的範例）。

## 使用 Cloudflare Workers (WebSocket) 對局

rshogi 的對局場亦提供 Cloudflare Workers 版本，該版本並非透過原生 TCP，而是以
**WebSocket** 連線。`csa_client` 會依據 `[server] host` 的 scheme 自動判別 transport，
因此只要指定 `wss://`，無須額外設定即可建立 WebSocket 連線
（`wss://` 的 TLS provider 會在二進位檔啟動時自動註冊）。

| transport | host 的寫法 |
|---|---|
| TCP (floodgate / shogi-server) | `host = "wdoor.c.u-tokyo.ac.jp"` + `port` |
| WebSocket (Workers) | `host = "wss://<主機>/ws/<room_id>"`（忽略 `port`） |

### LOGIN 與配對

Workers 版的 GameRoom 要求 LOGIN ID 由 **`<handle>+<game_name>+<color>`** 3 個部分
組成（以 `+` 分隔）。

| 部分 | 意義 |
|---|---|
| `<handle>` | 顯示名稱（任意字串） |
| `<game_name>` | **計時預設方案名稱**。請指定伺服器端 `CLOCK_PRESETS` 中已註冊的名稱 |
| `<color>` | `black`（先手） / `white`（後手） |

`password` 為 LOGIN 的**必填 token**，內容可為任意字串（不可省略。
僅當該 handle 已註冊於 `WORKERS_HANDLE_AUTH` 時才會進行驗證，其餘情況不作為驗證
用途）。配對有 2 種方式：

- **直接房間** `/ws/<room_id>`：2 人以**相同的 room_id、相反的 color** 連線即開始對局。
  `room_id` 須為 ASCII 英數字、`-` 或 `_`，長度 1〜128 字元。
- **大廳** `/ws/lobby`（`--lobby`）：傳送 `LOGIN_LOBBY` → 伺服器找到對手後
  通知 `MATCHED` → 自動連線至分配的房間。僅限**相同的 `<game_name>` 之間**才會配對。

> **先手與後手（`<color>`）務必彼此相反。** 由於伺服器不會自動分配或
> 隨機決定 color，雙方必須明確指定 `black` / `white`，且須為**相反的 color** 才能
> 配對成功（直接房間與大廳皆然）。即使 `room_id` / `game_name` 相同，
> 若 2 人選擇相同的 color，對局也不會成立。尚未支援「自動分配席位」。

公開執行個體可用的 `<game_name>`（計時預設方案範例）：

| game_name | 計時規則 |
|---|---|
| `floodgate-600-10` | 10 分鐘 + 10 秒讀秒（相容 Floodgate） |
| `byoyomi-120-5` | 2 分鐘 + 5 秒讀秒 |
| `byoyomi-msec-10-100` | 10 秒 + 0.1 秒讀秒（快速 smoke 測試用） |

### 加入公開執行個體

公開對局場的連線位址：

```
wss://rshogi-csa-server.sh11235.com/ws/<room_id>
```

TOML 範例（對手以 `white` 連線至同一個 room）：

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

使用二進位檔內建的預設選項 `--target production` 也能連上同一個伺服器（無須指定 URL）：

```bash
cargo run -p rshogi-csa-client --release -- \
  --target production \
  --room-id myroom-001 --handle alice --color black \
  --game-name floodgate-600-10 \
  --engine ./target/release/rshogi-usi \
  --options "Threads=4,EvalFile=/path/to/nn.bin"
```

大廳自動配對（與相同 `--game-name` 的對手依序對局）：

```bash
cargo run -p rshogi-csa-client --release -- \
  --target production --lobby \
  --handle alice --color black --game-name floodgate-600-10 \
  --max-games 0 \
  --engine ./target/release/rshogi-usi \
  --options "Threads=4,EvalFile=/path/to/nn.bin"
```

在大廳模式中需要 `--handle`、`--color`、`--game-name`，不需要 `--room-id`。
`game_name` 為 1〜32 字元的 ASCII 英數字、`-` 或 `_`，在隨附環境中請指定已註冊的計時預設方案名稱。
等待對手沒有 60 秒的上限。系統會依 `--keep-alive` 的間隔定期傳送 `LOBBY_PONG` 以維持註冊狀態，
也會回應 `LOBBY_PING`。若設為 0 則停止週期性傳送，註冊狀態可能會因超過伺服器 TTL 而失效。
遇到 `LOGIN_LOBBY:expired` 或連線失敗時，會在退避（backoff）等待後重新註冊。
雖然私人對局的伺服器協定支援 `free`，但此 CLI 的 `--color` 僅支援 `black` / `white`。
私人對局的邀請與參加請參閱[協定參考](csa-server/protocol-reference.zh-TW.md#921-workers-的私人對局)。

> 由於 `csa_client` 是透過原生路徑（不含 `Origin` 標頭）連線，請**不要指定**
> `ws_origin`。公開執行個體的 `WS_ALLOWED_ORIGINS` 是提供給瀏覽器用戶端
> 使用的 allowlist，若將 `ws_origin` 設為 allowlist 以外的值，將會收到 `403` 而被拒絕連線。

### 連線至自架的 Worker

若自行部署了 `rshogi-csa-server-workers`，請使用 `--host`（或 TOML）指定
該 URL。`--target` 固定指向本儲存庫單一帳號的 URL，因此請勿使用。

```toml
[server]
host = "wss://<your-worker>/ws/myroom-001"   # /ws/<room_id>
id = "alice+floodgate-600-10+black"           # <handle>+<game_name>+<color>
password = "anything"
floodgate = true
# 僅在 Worker 的 WS_ALLOWED_ORIGINS 不為空且透過瀏覽器路徑連線時設定：
# ws_origin = "https://<已登錄於 allowlist 的 origin>"
```

伺服器端的計時設定（`CLOCK_KIND` / `CLOCK_PRESETS`）與部署步驟請參閱
[`csa-server/clock_defaults.md`](csa-server/clock_defaults.md) /
[`csa-server/deployment.md`](csa-server/deployment.md)。
在 `CLOCK_PRESETS = "[]"`（未註冊預設方案）的 Worker 中，`<game_name>` 可為任意名稱，
全域預設計時器將套用至所有 game_name。觀戰與即時對局 API 請參閱
[`csa-server/viewer_access_control.md`](csa-server/viewer_access_control.md)。

## CSA 1.2.1 與賽前確認

- `REJECT:<game_id>` 視為對局不成立，不會傳送認輸或登出，而是直接在同一條連線上等待下一個 `Game_Summary`。不成立的對局不計入對局數。
- 送出 `AGREE` 後等待 `START` 不設時間限制，期間會持續執行所設定的 keep-alive 與停止要求檢查。若對局 ID 與通知不符，則以協定錯誤結束。若已處於停止狀態則不送出 AGREE 直接結束；省略 Game_ID 時，會將 START 時確定的 ID 儲存至棋譜與重新連線用的 summary。
- Ctrl-C 是要求中止等待或對局，並非要求等到對局結束才停止。送出 AGREE 後的停止並不會取消伺服器端已成立的對局。
- 進度 API 的 `GameSummary` 會針對每個候選對局觸發。收到 REJECT 後會由下一個候選取代，並於 `GameStarted` 時確定成立。若伺服器在 START 時才確定 ID，則會在 `GameStarted` 之前立即重新通知包含已確定 ID 的 `GameSummary`。
- 將共用及先後手各自的 `Time_Unit`（`sec` / `min` / `msec`，正整數倍）套用於起始棋步序列、我方棋步的回傳（echo）與對手棋步的計時更新。傳遞給 USI 時以毫秒為單位。
- CSA 棋譜與進度通知中既有的 `time_sec` 會換算為秒，並無條件捨去未滿 1 秒的部分。計時計算以及起始棋步序列與對手棋步的 JSONL `elapsed_ms` 則保留毫秒精度。
- 入玉會依據伺服器的 `Declaration:Jishogi 1.1` 設定 `CSARule27`。但由於明確指定的引擎選項優先順序較高，賽事用設定中請勿指定其他規則。

規格：[CSA 伺服器協定 ver.1.2.1](https://www.computer-shogi.org/protocol/tcp_ip_server_121.html)

## 棋譜、JSONL 與輸出

儲存設定、即時觀戰、重新連線後的棋譜接續與輸出格式，請參閱[紀錄參考](csa-client-records.zh-TW.md)。

評估值僅採用 score 與 PV 位於同一行的最後一筆主要 info（省略 `multipv` 或 `multipv 1`）。
若其後又出現僅含 score 或僅含 PV 的主要行，則不予採用。depth、nodes、time 等亦僅使用該行的數值。
會確認 PV 的開頭與所下棋步一致，且從實際下棋前的局面起所有棋步皆為合法棋步。
若該 PV 從對手前一手下棋前的局面起，所有棋步也皆為合法棋步，由於無法判別其屬於哪個局面的主要變例，故不附上評估值。
在對手尚未下棋的對局開始時，會略過此額外檢查。若因無歷史紀錄的重新連線等情況而無法得知前一個局面，則不為以打入開頭的 PV 附上評估值。
無法解析為棋步的詞彙（`win`、`resign`、`rep_draw` 等）及其後的內容會被截斷，僅檢查剩餘的 1 手以上。
即使能解析為棋步，若途中包含非合法棋步，則不會截斷，而是連同評估值一併省略。
不輸出主要變例的 engine，或回傳與最後一筆主線主要變例不同棋步的 engine，皆不會附上評估值。

### 終局理由的紀錄

已移至[終局理由與 CSA / JSONL 的對應表](csa-client-records.zh-TW.md#終局理由的記錄)。
