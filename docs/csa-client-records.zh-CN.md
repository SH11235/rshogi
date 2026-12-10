<!-- i18n-source: 0987eb79210d4043889fd9cf7ecfac1df6c15bd7 -->
[日本語](csa-client-records.md) | [English](csa-client-records.en.md) | **简体中文** | [繁體中文](csa-client-records.zh-TW.md)

# CSA 客户端的棋谱、JSONL 与输出

对应[连接与运行指南](csa-client.zh-CN.md)的记录参考文档。说明相关配置、输出格式以及重新连接后的记录处理。

## `[record]` — 棋谱保存

```toml
[record]
enabled = true
dir = "./records"
filename_template = "{datetime}_{sente}_vs_{gote}"
save_csa = true   # CSA 格式
save_sfen = true  # SFEN 局面序列（用于生成训练数据）
save_jsonl = true # 兼容 analyze_selfplay / kifu_player 的 JSONL（在 dir/jsonl/ 中每局 1 个文件）
# jsonl_out = "./runs/csa-jsonl" # 更改 JSONL 保存位置时使用
live_jsonl = false # 在对局中按手实时追加写入 JSONL（见下文）
```

模板变量：`{datetime}`, `{game_id}`, `{sente}`, `{gote}`

用于文件名的对局 ID 和对局者名称会保留 Unicode 字母、数字、`-` 和 `_`，其余字符均替换为 `_`。原始名称和 ID 会保留在棋谱内部。`filename_template` 适用于 CSA / SFEN / JSONL，并在末尾的对局双方组合之前插入基于完整精度对局开始时间、进程 ID 和对局 ID 生成的标识符。默认格式为 `<datetime>_<标识符>_<先手名称>_vs_<后手名称>`。即使使用自定义模板，也会在末尾补上实际的对局双方组合，使后手尚未走棋的记录也能以可汇总统计的方式命名。即使名称仅包含 `_vs_` 而不以实际后手名称结尾，也会同样补上对局双方组合。即使是在同一秒开始且对局者同名的对局，或是模板中不含日期时间的情况，也能区分各场对局。重新连接时会保留开始时间，live JSONL 与最终保存的文件也会使用相同的名称。已存在的完整文件不会被覆盖，而是作为保存错误报告。仅当对局中存在带评估值的着法时，才会生成 SFEN 文件。

JSONL 中的 `engine_cmd.label_black` / `label_white`、`move.engine`、`result.winner` 按相同规则使用 CSA 的玩家名称。`.` 和 `@` 等字符也会原样保留，仅对文件名进行安全字符替换。空名称会设为 `unknown`；若双方的标签相同，则分别附加 ` (black)` / ` (white)` 以在单局内加以区分。由于同名对局者的标签包含先后手信息，汇总统计多场对局时请确认实际的 meta 标签。

常规的英文字母、数字、`-` 和 `_` 组成的不同名称会原样保留。meta 中的 `source: "csa_client"` 用于将单局日志与成对对局的日志区分开来。不会改写过去的 JSONL 文件。在旧日志中，可能存在 meta 已进行 `_` 替换而 winner 仍为原始名称的情况，因此在汇总统计包含特殊字符的新旧标签时，需要对照原始 CSA 名称以及胜负对应的先后手。如果标签在替换后发生冲突，则无法唯一还原出原始名称。

`analyze_selfplay` 会以单局为单位汇总 CSA 的单局文件。对于不含 `source` 的旧日志，会依据现有 `engine_cmd.note` 中的 CSA client 标识文本进行判定；若存在显式的 `source`，则优先使用该字段。当旧日志中经过替换后的先手与后手标签发生冲突时，将拒绝汇总统计。由于 CSA 并非交换先后手的独立对局对，无论是否指定 `--allow-partial`，都会拒绝 `--sprt`。`floodgate_record` 在与旧日志对照时会对名称进行归一化处理，因此包含不同特殊字符的名称可能会被归为同一个统计键。如需依据 JSONL 中的原始标签加以区分，请注意这一点。

设置 `live_jsonl = true` 后，在对局过程中会将已确定的着法逐手追加写入 JSONL 文件（与 `save_jsonl` 路径相同）。使用 `kifu_player --tournament-dir <dir>/jsonl --live` 打开该目录后，即可**逐手实时观战己方引擎正在进行的对局并查看评估值**（不经过 wdoor，因此延迟较低）。正在追加写入的文件不包含 result 行，读取方会将其视为进行中的对局（胜负未知）。终局时，文件会像往常一样被替换为完整内容（包含 result 行）。追加写入失败时仅输出警告，对局继续进行。当 `save_jsonl = false` 时此设置无效。

### JSONL 的汇总统计

JSONL 仅用于本地分析，不会发送至服务器。为了保留无法从 CSA 的 `T<秒>` 中还原的毫秒级耗时以及 `nodes` / `nps` / `seldepth`，默认会进行保存。可通过 `--jsonl-out DIR` 或 `record.jsonl_out` 更改输出路径。设置 `record.save_jsonl = false` 可仅停用 JSONL 保存，设置 `record.enabled = false` 则停用全部记录。

```bash
cargo run -p tools --release --bin analyze_selfplay -- records/jsonl/*.jsonl
cargo run -p tools --release --bin analyze_selfplay -- --json records/jsonl/*.jsonl
```

每场对局写入 1 个 JSONL 文件，多场对局可通过上述 glob 模式一并汇总统计。其 schema 与 selfplay 相同，包含 `meta` / `move` / `result` 3 种记录。`meta.game_id` 保存对局 ID。`move.eval` 包含 `score_cp` / `score_mate` / `depth` / `seldepth` / `nodes` / `time_ms` / `nps` / `pv`。无法获取对手行棋时的 `eval`，且时间信息 `engine_timing` 仅记录己方引擎侧的数值。对局间隙从配置文件重新加载的选项，会记录在生效后开始的对局的 meta 中。不会改写变更前的对局记录或过去的 JSONL 文件。

由于无法从 CSA 获取对手的二进制文件路径和 USI 选项，`path_black` / `path_white` 中的对手一侧会记为 `remote:<player_name>`。用于汇总统计的 `label_*` 与 `winner` 遵循上述标签规则。

### 重新连接时的棋谱续写

如果在对局中断线并通过 `Reconnect_Token` 恢复连接，`csa_client` 会从对局开始局面起 replay 断线前保存在内存中的着法，并与重新收到的 `Game_Summary` 中的当前局面（棋盘、持驹、行棋方）以及 `Reconnect_State` 的 `Current_Turn` 进行比对。如果一致，则继承开始时间以及已有的着法和搜索信息，即使中途发生重新连接，也会将 `.csa` / `.sfen` / `.jsonl` 作为每局 1 个文件的完整连续记录保存。文件名中的 `{datetime}` 也会保持为最初的对局开始时间不变。

如果局面或 game ID、对局者、己方先后手不一致，则会输出 `[REC] resume 局面不一致` 警告，仅将 resume 局面之后的部分作为片段保存。此时所有格式的文件名末尾都会附加 `_reconnect_fragment`，CSA 文件中还会记录 `RECONNECT_FRAGMENT` 注释及不一致的原因。`kifu_publish` 会依据此末尾标记排除片段文件。`floodgate_record` 不会自动排除片段文件，因此在汇总统计全部对局的战绩时，请仅将完整连续记录归集到单独的输入目录中。

## 输出

### 日志

```
[2026-03-28T12:00:00.123Z INFO] CSA対局クライアント起動
[2026-03-28T12:00:00.456Z INFO] [CSA] ログイン成功: rshogi_v1
[2026-03-28T12:00:30.789Z INFO] [CSA] 対局開始: START:game123
[2026-03-28T12:10:15.012Z INFO] 対局 #1 結果: Win | 通算: 1勝 0敗 0分
```

使用 `--log-level debug` 会显示 CSA 通信和 USI 发送内容，使用 `trace` 还会显示包含搜索 info 在内的 USI 接收内容。

### 棋谱文件

按对局保存在 `records/` 目录下：

- `20260328_120030_<标识符>_rshogi_v1_vs_opponent.csa` — CSA 格式（带评估值注释）
- `20260328_120030_<标识符>_rshogi_v1_vs_opponent.sfen` — SFEN 局面序列（制表符分隔：SFEN、着法、评估值）

CSA 的格式采用与 wdoor (Floodgate) 公开棋谱相同的顺序。按着法行 → `T<秒>` 行 → `'** <先手视角评估值> <pv>` 行（注释对应紧邻的前一步着法）的顺序记录，并在末尾写入终局行（终局命令、`'summary:<原因>:<先手名称> <win|lose|draw>:<后手名称> <win|lose|draw>`、`'$END_TIME:YYYY/MM/DD HH:MM:SS`）。只有己方引擎的着法会记录评估值和主要变例，对手的着法没有 `'**` 行（对局过程中不会收到对手的评估值）。若要公开包含双方对局者评估值的棋谱，请使用 [kifu_publish](../crates/tools/docs/kifu_publish.md) 的 `wdoor` 导入 wdoor 版本。

- 无论运行机器的时区如何，`$START_TIME` / `'$END_TIME:` 均以 JST 记录（CSA 的时间不含时区标识，棋谱服务器按 JST 解析）。文件名中的 `{datetime}` 和 JSONL 中的 `timestamp` 保持为本地时间。
- 基本用时以 `$TIME_LIMIT:HH:MM+SS`（基本用时的时:分 + 读秒的秒数）记录，Fischer 加秒采用与 wdoor 相同的 `'Increment:<秒>` 注释记录。基本用时不足 1 分钟的零头直接舍去。
- 评估值仅使用同一行同时包含 score 和 PV 的最后一条主 info（省略 `multipv` 或为 `multipv 1`）。其后若出现仅含 score 或仅含 PV 的主 info 行，则不予采用。depth、nodes、time 等字段也仅使用所采用行的值。会验证 PV 的首步与着法一致，且从实际走棋前的局面出发所有着法均合法。若某条 PV 从对手上一步走棋前的局面出发也全部合法，由于无法判断它是哪个局面的主要变例，因此不附带评估值。在对手尚未走棋的对局开始阶段，省略此项额外检查。因无历史记录的重新连接等情况导致前一局面未知时，对以打入开头的 PV 不附带评估值。无法解析为着法的词元（`win`、`resign`、`rep_draw` 等）及其后续部分会被截断，并对其余至少 1 步进行检查。若能解析为着法但中途出现非法着法，则不截断 PV，而是省略整条 PV 及其评估值。对于不输出主要变例的引擎，或返回与最后一条主 PV 不同着法的引擎，不会附带评估值。CSA 棋谱、JSONL 中的评估值以及着法事件的搜索信息均适用相同条件。中间过程的 `SearchInfo` 事件会保留各项的最后观测值。
- 胜负结果由 `'summary:` 行承载。凡是决出胜负的对局都会写入该行。

旧版 `csa_client` 会将评估值以 `'* <评估值> <pv>` 的形式写在着法**之前**，且不写入 `'summary:` / `'$END_TIME:`。`kifu_player` 等读取端同时兼容这两种格式。

#### 终局原因的记录

服务器在最终结果（`#WIN` / `#LOSE` / `#DRAW` / `#CENSORED` / `#CHUDAN`）之前发送的原因行，会记录到 JSONL 的 `result.reason` 以及 CSA 的终局行中。

| 服务器的原因行 | JSONL `reason` | CSA 终局命令 | `'summary:` 中的原因 |
|---|---|---|---|
| `#RESIGN` | `resign` | `%TORYO` | `toryo` |
| `#TIME_UP` | `time_up` | `%TIME_UP` | `time up` |
| `#ILLEGAL_MOVE` | `illegal_move` | 无 | `illegal move` |
| `#JISHOGI` + `#WIN` / `#LOSE`（入玉宣言成立） | `win_declaration` | `%KACHI` | `kachi` |
| `#JISHOGI` + `#DRAW` | `jishogi` | `%JISHOGI` | `jishogi` |
| `#OUTE_SENNICHITE` | `oute_sennichite` | 无 | `oute_sennichite` |
| `#SENNICHITE` | `sennichite` | `%SENNICHITE` | `sennichite` |
| `#MAX_MOVES` | `max_moves` | `%MAX_MOVES` | `max_moves` |
| `#ABNORMAL`（对手断线等） | `abnormal` | `%CHUDAN` | `abnormal` |
| 未知原因行 + `#WIN` / `#LOSE` | `abnormal` | `%CHUDAN` | `abnormal` |
| `#CHUDAN` | `interrupted` | `%CHUDAN` | （不写入） |
| 无原因行的 `#WIN` / `#LOSE` | `win` / `lose` | `%TORYO` | `toryo` |
| 无原因行的 `#DRAW` | `sennichite` | `%SENNICHITE` | `sennichite` |

- 犯规判负和连续将军造成的千日手与 wdoor 的实际棋谱一致，不写入 `%` 命令，直接以 `'summary:` 结尾。
- 如果在己方着法的回显返回之前即告终局（如己方犯规着法、超时判负后送达的着法），由于该着法未被服务器受理，不会写入 CSA / SFEN / JSONL 的着法中。犯规判负时，会在 CSA 中以 `'ILLEGAL_MOVE(<着法>)` 注释的形式保留。
- 如果在己方发送 `%TORYO` / `%KACHI` 之后未收到服务器结果就断开了连接，JSONL 会记录已发送的命令（`resign` / `win_declaration`），但由于胜负尚未确定，CSA 仅以 `%CHUDAN` 结尾（不写入 `%TORYO` / `%KACHI`，也不写入 `'summary:`）。所有未决出胜负的对局无论原因如何均作同样处理。
- 对局中途与服务器断开连接的对局不记录终局原因，CSA 记录到最后一步着法为止。
- `'summary:` 中的原因沿用了 wdoor 实际棋谱（2026 年 6〜7 月约 2.4 万局）中出现的 9 种写法（`toryo` / `time up` / `sennichite` / `kachi` / `abnormal` / `illegal move` / `oute_sennichite` / `max_moves` / `oute_kaihimore`）。`oute_kaihimore`（未应将）在协议上作为 `#ILLEGAL_MOVE` 传回而无法区分，因此统一写作 `illegal move`。`jishogi` 是 wdoor 中没有的自有标签。

对于内置 CSA 服务器，也通过真实的 `GameRoom` 与 TCP 连接进行集成测试，验证毫秒及分钟计时器的走棋通知与 `Time_Unit` 的一致性。对局者的剩余时间与服务器的扣时结果一致，保存的 CSA V2 棋谱的用时仍以秒为单位。

在接收摘要正文期间也会检查停止请求，因此即使面对发送未完成正文的服务器，也能通过 Ctrl-C / sink 停止退出等待。

JSONL 中的未决结果会记录为 `outcome: "interrupted"`（中断）/ `"censored"`（强制终止），且不附带 `winner`。`reason` 会保留接收到的原因；若记录为空，则使用 outcome 的值。旧格式的 `draw` + `reason: "interrupted"` / `"censored"` 仍可识别为未决，但仅保留 `draw` / `max_moves` 的日志无法区分并还原和棋与强制终止。

### 保存失败时的处理

如果已有文件包含其他内容，或同一对局的 JSONL 已经完成，则不作修改。在恢复或最终确定 live JSONL 时，会校验对局 ID、开始时间、未完成状态以及与已有内容的一致性。如果存在同名的 `.jsonl.tmp` 文件，同样不会覆盖。请先确认没有其他保存进程正在运行，再将残留的临时文件移至别处备份，并检查已保存的棋谱。

### 区分先后手的总基本用时

分别按先手和后手读取 `Game_Summary` 中的 `Time+` / `Time-`，并将各自的剩余时间传递给引擎的 `go btime ... wtime ...`。JSONL 中的 `meta.settings.btime` 表示先手的初始基本用时（ms）；当总基本用时、读秒、加秒等计时设置因先后手而异时，会额外添加表示后手初始基本用时（ms）的 `wtime`。即使仅有读秒或加秒不同，也会添加 `wtime`，但它并不表示后手的读秒或加秒。`byoyomi` / `binc` 与以往一样使用先手的值。若不存在 `wtime`，则表示先后手共用同一设置。CSA 的 `$TIME_LIMIT` 表示先手的计时器；当双方计时设置不同时，会通过 `'Time+:Total_Time_Ms:...,Byoyomi_Ms:...,Increment_Ms:...` 和 `'Time-:Total_Time_Ms:...,Byoyomi_Ms:...,Increment_Ms:...` 注释以毫秒为单位保留双方的值。先后手相同时，记录格式保持不变。
