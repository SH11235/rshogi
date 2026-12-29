<!-- i18n-source: 5cf83508deb6a4d126fd223cdd9ff16e316e6898 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-usi

rshogi 引擎的 USI（Universal Shogi Interface）协议实现。

## 特性

- **完整的 USI 协议支持** - 兼容 ShogiGUI、Shogidokoro 等 GUI 软件
- **NNUE 评估** - 使用神经网络实现高质量的局面评估
- **可配置选项** - 线程数、哈希表大小和时间管理参数
- **跨平台** - 支持 Windows、macOS 和 Linux

## 安装

```bash
cargo install rshogi-usi
```

或从源码构建：

```bash
cargo build --release -p rshogi-usi
```

## 使用方法

直接运行引擎：

```bash
rshogi-usi
```

引擎将以 USI 模式启动，等待来自 stdin 的命令。

`rshogi-usi --source-version` 不会启动 USI，而是单行输出构建所用源码的版本 `source-version <版本>` 后退出。
`book_mine tree` 用它来确认其他机器上的搜索条件是否一致。

- 版本主体是将引擎源码（`crates/rshogi-core`、`crates/rshogi-book`、`crates/rshogi-usi` 及根目录下的 `Cargo.toml`、`Cargo.lock`）
  在 HEAD 中对应的 git tree / blob id 汇总生成的 id。仅修改 tools 或 docs 的 commit 不会改变该值
- 若上述源码的已跟踪文件存在未 commit 的更改，则会附加 `-dirty`
- 在启用的 feature 中，除已确认不影响搜索与评估结果的外，其余会按名称顺序附加在 `+` 之后
  （判定逻辑位于 `crates/rshogi-core/build/result_features.rs` 和 `crates/rshogi-usi/build/source_version.rs`；新增 feature 默认会附加）
- 若缺少 git、git 执行失败（例如因 `safe.directory` 被拒绝等），或未在 git 工作树顶层目录下构建，则版本为 `unknown`
- 面向 CPU 的优化（target-cpu、SIMD、build profile）不包含在版本中

搜索过程中收到 `isready` 时，不会停止搜索，而是直接返回 `readyok`。清空 TT / EvalHash
以及准备模型和开局库会在空闲等待阶段的 `isready` 中执行。请遵循 USI
规范，在停止搜索后再发送 `setoption`，随后发送 `isready` 使设置生效。

### 时间分配诊断日志

在环境变量中设置 `RUST_LOG=rshogi_core::search::time=trace` 后，引擎会将时间分配与
迭代加深的诊断信息输出到 stderr。该功能默认关闭，且不会输出到 USI 的 stdout。

```bash
RUST_LOG=rshogi_core::search::time=trace rshogi-usi 2> time-trace.log
```

`event=init` 表示输入时钟参数、选项以及初始参考时间（`optimum_ms`）和上限时间（`maximum_ms`）。
`iteration_start` / `iteration_end` 表示主线程迭代的开始与结束，
`iteration_ms` 为该次迭代耗时，`aborted` 为是否中断，`main_nodes` 为主线程的累计节点数。
`score_raw` 采用内部评估单位，未必与 USI 的 score cp 处于同一尺度。
在被中断的迭代中，`best_move` / `score_raw` 可能包含未确定的值，不一定与最终的 `bestmove` 一致。

`factors` 表示评估值下降（`falling_eval`）、最佳着法稳定性（`stability`）、前次稳定性
（`previous_stability`）、缩短率（`reduction`）以及基于变更次数的延长率（`instability`）。
`evaluation_reference` 以内部单位输出该次迭代的最佳值，以及用于计算评估值下降的前一步平均值和历史迭代值。
在首次搜索中，前一步平均值是未设置的哨兵值，评估值下降系数可能会达到上限。
`iteration_budget` 中的 `target_ms` 为修正后的目标时间，`nodes_effort` 为最佳着法累计节点占比的
100000 倍。在直接用满读秒的情况下不使用修正系数，因此不会输出 `factors`。

`deadline_request` 为预定结束的请求，`reason` 用于区分超过目标（`target`）、超过上限（`maximum`）、
节点集中（`nodes_effort`）以及 ponderhit 后的结束请求（`ponderhit`）。
`deadline` 中的 `deadline_ms` 为取整后的预定结束时间，`stop` 为依据该期限或迭代边界阈值等作出的停止判定。
stop 请求会记录为 `reason=external`。在内置的分析会话中，分析预算耗尽也归入此原因。
同一请求可能会在多个判定点被重复记录。
若请求发生在 ponder 期间，不会立即设置期限，而是在 hit 之后再预定。超过目标或上限，
并不意味着会在同一时刻立即停止。

`elapsed_ms` 与 `deadline_ms` 从 go 开始计时，`effective_elapsed_ms` 从 ponderhit 后（hit 前则从 go 开始）计时。
在常规 go 中，两者的计时基准相同。日志记录的是时间管理的判定，并不会对发现将死等原因导致的
所有搜索结束情况进行分类。由于日志输出耗时也会计入搜索时间，
请勿将启用诊断日志后的运行结果作为速度对比的依据。

### 设置局面 (`position`)

使用 `position startpos [moves ...]` 或 `position sfen <SFEN> [moves ...]` 设置局面。
引擎会校验 SFEN 的结构、各类棋子的数量以及整个着法序列的语法和合法性，仅在全部通过时才更新局面与对局历史。
若检测到非法的 SFEN、着法语法、移动/升变/打入，或使己方玉将暴露于将军之下的着法、打步诘等问题，
会向标准输出写入 `info string Error parsing position: ...`，并保留上一个正常的局面、历史记录以及
用于 ponder 的局面命令，继续接收后续命令。
SFEN 的手数为正整数，省略时默认为 1。着法末尾包含多余字符时也会报错。
引擎也接受用于诘将棋等场景的不含玉将或棋子较少的 SFEN。双方玉将各允许 0~1 枚，
同一方存在多枚玉将的 SFEN 会被拒绝。在校验着法时，
若不存在己方玉将，则不适用解除将军、玉将移动和牵制的约束；若不存在对方玉将，则不适用打步诘的约束。
棋子走法、升变、持驹、二步、无路可走的约束，以及禁止吃掉实际存在的对方玉将的规则仍然保留。
即使输入时非行棋方的玉将正被将军，引擎也会接受，并在历史记录中保存每步走棋后的实际将军状态。
形成将军的步兵打入，仅在存在能同时解除所有将军（包括既有的将军）的合法应手时才会被接受。

有限停着权（pass rights）扩展的格式为 `position startpos [passrights <先手> <后手>] [moves ...]`，
也可指定在 `sfen` 之后。显式指定的两个值范围均为 0~15，且必须同时提供。
启用 `PassRights` 时，若省略则使用 `InitialPassCount`；未启用时，校验后的值不会生效。
`moves` 中的 `pass` / `0000` 仅在启用停着权、仍有剩余次数且行棋方未被将军时才会被接受。

### USI 选项

| 选项 | 说明 | 默认值 |
|--------|-------------|---------|
| `Threads` | 搜索线程数（`go nodes N` 限制所有线程的节点总数） | 1 |
| `NumaPolicy` | `none` / `auto`。仅在 Linux 上可用 CPU 跨越 2 个及以上 NUMA node 时，`auto` 会按 CPU 数量比例将搜索线程分配至各 node 并绑定到对应 node 的 CPU 集合，同时为每个 node 各自保留一份 NNUE 权重副本。副本存放在各进程的私有堆中，因此会额外占用“权重大小 × node 数量”的内存；即使进程间将权重置于共享内存中，也不会减少这部分开销。置换表、EvalHash 以及线程间共享的历史表仍像以往一样共用一份。置换表会在 isready（修改 `USI_Hash` 或 `Threads` 之后）时清空，并按线程数比例划分区间，分别放置在各 node 的内存中。当仅有 1 个 node 或处于非 Linux 环境时，其行为与 `none` 相同，并通过 `info string` 输出原因。副本会在 isready（修改评估函数或 Threads 之后）时重新创建。若无法创建副本，则输出原因并回退到与 `none` 相同的行为，在再次发送 `setoption name NumaPolicy value auto` 前保持无效。由于各副本的数值完全相同，评估值与 `none` 没有差别 | none |
| `USI_Hash` | 哈希表大小（MB） | 256 |
| `EvalHash` | 评估哈希表大小（MiB，0 表示空表） | 256 |
| `UseEvalHash` | 使用评估哈希表（设为 false 时也会跳过 `EvalHash` 表的分配） | false |
| `EvalHashLargePages` | 尝试为 EvalHash 分配 Large Pages（设为 false 时使用常规 Vec 分配） | true |
| `NetworkDelay` | 网络延迟补偿（ms） | 0 |
| `NetworkDelay2` | 针对不确定情况的额外延迟 | 0 |
| `NodesTime` | 非 0 时将 1 ms 计为 N 个搜索节点，按节点数管理用时（基本用时、读秒、加秒）。同一局面、同一用时下的着法不受机器速度和负载影响（单线程、清空置换表时）。节点预算根据一局中首次 `go` 的时间生成，之后不再使用 GUI 发送的剩余时间（在 `usinewgame` 或修改该值时重新生成）。该值应远小于实际 NPS ÷ 1000，否则会在 GUI 的计时中超时。`go movetime` 也按节点数计算（达到 `movetime` × N 个节点时停止）。`go ponder` 的搜索和定式着法不扣除剩余预算，也不加秒。每 512 个节点进行一次停止判断，不使用 `GameMateThreads` 的将死搜索。请勿与对局工具的 `--nps-scaling`（会重复修正时钟）或 `USI_Ponder` 同时使用 | 0 |
| `SoftStopVotePct` | 非 0 时，在多线程的计时搜索中，各线程根据自己最佳着法的稳定度判断是否达到目标用时，达到的线程数不少于全部的该百分比（向上取整）时停止（50 为过半数）。主线程也计为一票，按最大用时截止仍只由主线程判断。没有进行搜索的辅助线程时（如单线程）、`go ponder`、`go rtime` 和读秒用尽的局面仍只由主线程判断。仅限原生版本。0 为只由主线程判断 | 0 |
| `EvalFile` | NNUE 模型路径 | `eval/nn.bin` |
| `LS_BUCKET_MODE` | LayerStacks 的外部 routing 设置。可选 `progresskpabs`、`progresskpabsq16`、`kingrank9` | 未设置 |
| `LS_PROGRESS_BUCKETS` | 进度 routing 的 bucket 数量。1~64，0 表示未设置 | 0 |
| `LS_PROGRESS_COEFF` | 进度系数文件路径 | 未设置 |
| `SPSAParamsFile` | 搜索与网络的 SPSA 参数文件（`.params`）。设为 `<auto>` 时，读取与可执行文件同目录下的 `spsa.params`。优先级高于编译时固化到构建中的值（[构建指南](../../docs/build.zh-CN.md#嵌入-spsa-参数值)）。在启用 `fixed-search-params` 的构建中，搜索参数值无法更改 | `<auto>` |
| `SPSA_*` | 用于调整搜索常量。在已嵌入参数值的构建中不会对外通告（但仍接受通过 `setoption` 指定；在启用 [`fixed-search-params`](../../docs/build.zh-CN.md#固定搜索参数以提高速度fixed-search-params) 的构建中，与嵌入值不同的指定不会生效） | 各常量的默认值 |
| `SPSA_NET_*` | 由 `--spsa-net-spec` 通告的 LayerStacks 网络系数增量。在已嵌入参数值的构建中不会对外通告 | 0 |
| `TreeSamplePpm` | 仅在使用 `--features search-tree-sample` 构建时通告。对搜索树中实际计算过静态评估的局面采样的概率（百万分率，0〜1000000）。只采样安静的局面：不被将军、至少有一步安静的合法着法、且没有 SEE 为正的吃子和 SEE 不小于 0 的升变。0 表示不采样。只对普通搜索采样，`go mate` 和定式着法不采样。一次 `go` 最多保留 524,288 个样本，超出部分从搜索后半段的局面开始丢弃；1 亿节点的搜索建议不超过 16000 左右。只有搜索的 main 线程会采样 | 0 |
| `TreeSampleOut` | 保存采样局面的文件夹。每个进程新建自己的 `tree-sample-<pid>-<文件创建时刻>.psv` 写入，达到 256 MiB 后关闭并换用新文件（多台机器写入同一个文件夹也不会写到同一个文件）。PSV（40 字节）中的评估值是采样时由所用评估函数计算的静态评估值（引擎内部单位，以行棋方为视角；0 表示没有评估值，因此恰好为 0 的局面写为 1）。着法、胜负均为 0。用于训练的评估值请用 [rescore_psv](../tools/docs/rescore_psv.md) 重新添加。每次 `go` 会在 `bestmove` 之前输出 `info string tree_sample written=… drawn=… accepted=… dropped_full=…`，`dropped_full` 不为 0 说明 `TreeSamplePpm` 过高。写入失败时输出警告并丢弃样本，文件恢复到最后一次成功的位置；恢复也失败时会输出警告并不再写入，需要检查文件末尾。可以指定 NFS、sshfs 等挂载路径，但写入卡住时 `bestmove` 和 `stop` 也会卡住（写到本地、再另行传输已关闭的文件更安全）。`TreeSamplePpm` 为 0 或 `TreeSampleOut` 未设置时不采样 | 未设置 |
| `TreeSampleSeed` | 采样的随机数种子。每次 `go` 使用不同的序列。0 表示按进程由时刻和 pid 决定；非 0 时，按相同顺序对相同局面做静态评估会采到相同的局面（并行搜索或按时间停止的搜索中评估顺序会变） | 0 |
| `MateHashMB` | `go mate`（df-pn）的置换表大小（MB） | 64 |
| `MateThreads` | 使用 `go mate` 求解单个局面时的线程数。所有线程共享置换表。前 1 万个节点使用单线程求解，若仍未得出结论则切换为并行（简单局面不受影响）。设为 2 及以上时可加速难题求解（8 线程约提速 2~3 倍），但搜索的节点数将不再具有确定性 | 1 |
| `GameMateThreads` | 常规对局中用于将死搜索的最大线程数。0 表示禁用。仅限原生版 | 0 |
| `MateShortest` | `go mate` 的走法求解方式。`Off`（常规：快速判断是否能够将死，走法序列不一定最短）、`Tsume`（最短将死路线（诘将棋规则）：不计入无用合驹，手数相同时避免剩余持驹）、`All`（最短将死路线（全部应手）：将所有合驹均视为守方应手计入）、`Estimate`（作意推定：不证明最短性，快速推定诘将棋规则下的解题走法）。详见下文的“将死搜索”。无论哪种方式，将死与无强制将死的判定结果完全相同，但求解最短将死路线会相应增加耗时 | Off |
| `MateRecapturableFutile` | 当 `MateShortest` 为 `Tsume` 或 `Estimate` 时，即使守方能将吃掉合驹的棋子反吃，只要不延长将死手数，该合驹也视为无用合驹。详见下文的“最短将死路线” | false |
| `MateMode` | `go mate` 的搜索策略。`Speed`（速度优先，适用于无强制将死居多的叫杀判定：置换表仅匹配完全一致的局面，也不估算子节点的初始值）、`Power`（解题能力优先：利用证明驹与反证驹将结果复用到持驹不同的局面，根据局面估算子节点的 pn/dn 初始值，并使用 WPNS 计算攻方局面的 dn。在能够将死的问题、长手数问题及难题中可减少节点数，并能在较小置换表下解出更多问题，但单节点开销更大，且在判定无强制将死时节点数会增加） | Power |
| `DeclarationThreads` | `go declaration` 的线程数。仅限原生版（以下名称中含 `Declaration` 的选项相同） | 1 |
| `GameDeclarationThreads` | 常规对局中用于入玉宣言搜索的最大线程数。0 表示禁用 | 0 |
| `DeclarationHashMB` | 入玉宣言搜索的置换表与证明记录使用的内存大致用量（MB）。为全部线程的合计，与 `USI_Hash` 分开分配。不包含搜索历史表（每线程约 90 MB）。增加 `DeclarationThreads` 时请一并增大 | 256 |
| `DeclarationEvalFile` | 仅供入玉宣言搜索使用的 NNUE 模型路径。为空时使用 `EvalFile` 的评估函数 | 空 |
| `DeclarationFvScale` | `DeclarationEvalFile` 评估函数的 FV_SCALE。0 表示自动判定。不使用主搜索的 `FV_SCALE` | 0 |

`PassRights` / `InitialPassCount` / `PassMoveBonus` / `PassRightValueEarly` / `PassRightValueLate`
用于配置可选的有限停着权规则。在所有构建中，局面和着法生成均支持该规则，且 `PassMoveBonus` 始终生效。
仅当引擎在构建时启用了 `search-pass-rules` feature（默认关闭，在 `cargo xtask build`
预设中也默认关闭），搜索才会加入停着权评估项（`PassRightValueEarly` / `PassRightValueLate`）并在空着剪枝中使用 PASS。
未启用该 feature 时，若开启 `PassRights`，引擎会输出提示信息。

`SPSA_NET_*` 选项会在下一次 `isready`、`usinewgame` 或 `go` 时从模型重新加载并生效；
因此连续修改多个选项也只会触发一次重新加载。

使用 tatara 的 `--bucket-mode spec --bucket-spec <axes>` 输出的 LayerStacks 网络，
通过 `EvalFile` 指定后，会根据网络中的 `ls_bucket=` 选择 bucket。
各轴以 `+` 分隔，数量为 1~3 个，最左侧为最高位。各轴 bucket 数量的乘积
最大为 64（带 PSQT 时最大为 32），且必须与网络中存储的输出 bucket 数量一致。
例如 `ls_bucket=handmajor4+ownking:2/3/7+oppking:2/3/7` 对应 64 个。
请将 `LS_BUCKET_MODE`、`LS_PROGRESS_BUCKETS`、`LS_PROGRESS_COEFF` 保持未设置状态。
若其中任意一项设置了值，`isready` 将报错。
对于不含 `ls_bucket=` 的 LayerStacks 网络，请通过 USI 选项指定训练时的 routing。

### 用于固定选项的文件 (`engine_options.txt`)

将 `engine_options.txt` 放在与可执行文件相同的目录中，引擎每次收到 `isready` 时都会读取该文件，应用并固定其中指定的选项。
这样在分发评估函数及其配套设置时，无需在 GUI 中手动配置即可正确加载。

```text
# 按“名称 值”、“名称=值”，或与 usi 响应相同的“option name 名称 type 类型 default 值”格式编写
EvalFile eval/nn.bin
FV_SCALE=14
LS_BUCKET_MODE progresskpabsq16
```

- 已固定的选项不会被后续的 `setoption` 修改（会输出 `info string ... setoption ignored`）。
  文件设置始终优先于 GUI 设置。若固定了 `SPSA_*`，也不会被 `SPSAParamsFile` 或 `spsa.params` 覆盖。
  已嵌入参数值的构建不会在 `usi` 中通告 `SPSA_*` / `SPSA_NET_*`，但仍可通过此文件固定。
  在启用 `fixed-search-params` 的构建中，与嵌入值不同的 `SPSA_*` 不会生效，并会输出警告（`SPSA_NET_*` 仍可固定）。
- 修改文件中的值后，会在下一次 `isready` 时生效。即使删除了某一行或整个文件，已固定的状态仍会一直保持，直到重启引擎。
- 若同一名称出现在多行中，则以最后一行生效。对于值不符合 `usi` 所声明类型或范围的行，引擎会输出警告并跳过（也不会固定）。
- `EvalFile` / `DeclarationEvalFile` / `LS_PROGRESS_COEFF` / `SPSAParamsFile` / `BookDir` / `BookExploreFile` 的相对路径
  会以 `engine_options.txt` 所在目录为基准解析（`BookFile` 仍沿用 `BookDir` 作为基准路径）。
- 选项名称不区分大小写。遇到未知名称或无法解析的行时，同样会输出 `info string Warning` 并跳过。
  使用 `=` 时，可编写如 `Skill Level=10` 这样包含空格的名称。空行以及以 `#` 或 `//` 开头的行会被忽略。
- `engine_options.txt` 固定从可执行文件所在目录读取，不依赖 GUI 设置的当前工作目录。
- 通过对局或 SPRT 工具运行时同样会读取该文件，且优先级高于工具发送的 `setoption`。
  对于 `book_mine` / `book_extend` / `book_rescore` / `rescore_psv` / `spsa` 以及 `gensfen`（外部引擎），
  由于该文件会导致条件指纹或输入保护无法反映实际设置，若引擎可执行文件所在目录中存在此文件，程序会报错并中止运行。

## 普通对局中的辅助将死搜索

当 `Threads=2`、`GameMateThreads=1` 时，在带计时的普通搜索中，若存在合法的将军候选着法，最多分配 1 个线程用于将死搜索。普通搜索至少保留 1 个线程。`Threads=1` 时不会启动。将死搜索使用 `MateMode` 和 `MateHashMB`。不要求将死手数最短，`MateThreads` 和 `MateShortest` 适用于传统的 `go mate`。

基于对局历史和 `MaxMovesToDraw` 的上限（512 手的对局中设为 `512`）验证对手的全部合法应手，若在时限内得出结果则返回将死着法。若未能及时完成验证或搜索中断，则返回普通搜索的结果。线程分配在开始走棋搜索时决定。队列中残留的旧将死结果不会影响下一次搜索的走棋。该功能用于有计时限制的对局，在 `ponder`、固定深度、固定节点、MultiPV 以及 Try 规则下不会启动。默认值为 `0`。

## 将死搜索 (`go mate`)

使用 df-pn 将死搜索响应 USI 规范的 `go mate`。其响应格式与普通搜索（`bestmove`）不同。

```text
go mate <毫秒>      # 带时间限制
go mate infinite      # 直到 stop（仅 go mate 或 0 毫秒效果相同）
```

| 响应 | 含义 |
|------|------|
| `checkmate <着法序列>` | 行棋方持续将军并将死对手的走法序列（USI 记法，空格分隔）。不一定是最短将死路线（在最短将死路线模式下为解题走法） |
| `checkmate nomate` | 无强制将死（攻方着法全部为将军，守方按包含合驹与不升变在内的全部应手判定） |
| `checkmate timeout` | 未能判定（达到时间限制或收到 `stop`、达到搜索深度上限 2048 手（wasm 下为 1024 手）、将死走法序列还原失败）。并不表示无强制将死 |
| `checkmate notimplemented` | 无法处理的局面（守方（非行棋方）没有玉将，或非行棋方正被将军） |

- 问题按“从给定局面出发，行棋方能否将死对手”求解。不参考 `position ... moves ...` 中的走法序列（对局历史），搜索过程中回到同一局面的走法（包括连续将军造成的千日手）视为攻方失败。
- 即使行棋方正被将军，也会从化解将军的同时反将对手的着法（反将军）开始求解。
- 会导致打步诘的步兵打入不能作为攻方的着法。
- 攻方没有玉将的局面（诘将棋）同样可以求解。对于诘将棋中将剩余棋子归为守方持驹的约定，请在 SFEN 中将其写为守方的持驹。
- 局面是否相同通过 64bit 哈希键判定。
- 大约每隔 1 秒输出一次 `info time <ms> nodes <n> nps <nps>`。
- 判定“叫杀（詰めろ）”时，请发送轮到对手走的局面（翻转 SFEN 中的行棋方）。行棋方正被将军的局面无法翻转行棋方，请由调用方提前排除。

### 最短将死路线 (`MateShortest`)

通过 `setoption name MateShortest value <Off|Tsume|All|Estimate>` 选择 `checkmate <着法序列>` 返回走法序列的求解方式。

| 值 | 名称 | 走法序列 |
|---|---|---|
| `Off`（默认） | 普通 | 快速检查能否将死。返回的走法序列不一定最短 |
| `Tsume` | 最短将死路线（诘将棋规则） | 证明将死后，按诘将棋规则求解解题走法（见下文） |
| `All` | 最短将死路线（全部应手） | 证明将死后，将包括合驹在内的所有应手都计为守方着法，求解最短将死路线。不比较剩余持驹 |
| `Estimate` | 作意推定 | 证明将死后，按与 `Tsume` 相同的无用合驹计数方式推定解题走法（见下文）。不一定最短 |

在最短将死路线（`Tsume` / `All`）模式下，攻方持续将军并以最少手数将死对手，守方则选择能坚持最久的应手。
`Tsume` 还会采用以下规则：

- 无用合驹不计为守方的着法。所谓无用合驹，是指当将军棋子吃掉该合驹（包括打入和中合）后，守方无法反吃该棋子，且将被吃棋子退回守方持驹后的局面将死手数，小于或等于守方以非打入应手逃脱时的将死手数（若无则为 0）的合驹。仅仅多出吃掉合驹这 2 手的合驹属于无用合驹；如果合驹被吃后将死手数增加，则该合驹计为有效合驹；如果守方能反吃吃掉合驹的那枚将军棋子，默认也计为有效合驹（可通过下述 `MateRecapturableFutile` 更改）。移动合驹不视为无用合驹。走法序列的最终局面中，可能只剩下守方的无用合驹。
- 将 `MateRecapturableFutile` 设为 `true`（默认 `false`）后，即使守方能反吃吃掉合驹的那枚棋子，只要将被吃棋子退回守方持驹后的局面（守方的反吃也计入应手）的将死手数，小于或等于守方以非打入应手逃脱时的将死手数，该合驹也视为无用合驹。因反吃而使将死手数增加的合驹，以及守方没有非打入应手时能够反吃的合驹，仍计为有效合驹。此设置用于与不计入仅多出 2 手的合驹的作品的手数保持一致。
- 若守方不同应手的手数相同，则选择使攻方在将死时没有剩余持驹的应手（攻方也会在最短的将军着法中，选择没有剩余持驹的走法序列）。

`Estimate`（作意推定）会在 `Tsume` 用于证明最短性（手数缩短 2 手即无法将死）的搜索中，按每步的节点数预算（10 万节点）截断。攻方选择在预算内能尽量缩短手数的将军着法，守方则选择即便在预算内缩短后仍能坚持最久的应手。对于长手数作品，其速度比 `Tsume` 快几个数量级，且多数情况下会得到相同的走法序列，但不一定就是解题走法。若攻方未能充分缩短将死手数，结果会比解题走法更长；若守方选择了实际上会被更快将死的应手，结果则会比解题走法更短。置换表（`MateHashMB`）较小时更容易偏离正确结果。不比较剩余持驹。

`Tsume` 内部也会先执行作意推定，再证明按该手数可以将死且缩短 2 手即无法将死（若推定有误，则按传统方式每次缩短 2 手逐一证明）。无论推定结果如何，最终得到的都是最短将死路线。

`Tsume` / `All` / `Estimate` 三种模式均遵循以下说明：

- 不报告余诘和变同（仅返回其中 1 条走法序列）。`Tsume` 走法序列的余诘、非限定和变同可用 `mate_bench` 的 `--check-work` 检查（[用法](../tools/docs/mate_bench.md)）。
- 若在求出走法序列之前达到时间限制或收到 `stop`，则返回 `checkmate timeout`（`Tsume` 的无用合驹判定和剩余持驹比较也会一直执行到计算完毕）。
- 在求解走法序列的各阶段中，证明最短性的搜索（例如 `Tsume` 中证明缩短 2 手无法将死）以及推定过程（`Estimate` 和 `Tsume` 中途的推定）中用于缩短将死手数的搜索，会使用 `MateThreads` 指定的线程数求解；选择走法序列的搜索则使用 1 个线程求解。

## 入玉宣言搜索 (`go declaration`)

证明走棋方无论对手如何应对都能达成入玉宣言胜（或将死）的搜索。
与只检查连续将军的 `go mate` 不同，它也会搜索不将军的着法，寻找直到宣言为止的走法。仅限原生版。

```text
go declaration <毫秒>        # 带时间限制
go declaration infinite      # 直到 stop（仅 go declaration 或 0 毫秒效果相同）
```

| 响应 | 含义 |
|------|------|
| `declaration <走法序列>` | 已证明。走法为 USI 格式，以空格分隔；以宣言结束时最后为 `win`，以将死结束时最后为将死的着法。不一定最短 |
| `declaration notfound` | 查遍进攻候选仍未能证明。并不证明不存在宣言胜。因千日手或 `MaxMovesToDraw` 手数而已经终局的局面也会返回此结果 |
| `declaration timeout` | 在时间限制或 `stop` 之前未能证明 |
| `declaration notimplemented` | 不支持的规则或局面（`EnteringKingRule` 不是点数法、双方的玉不齐全、非走棋方正被将军、启用了 PASS 权） |

- 进攻着法通过评估函数的搜索筛选候选，对手的着法则检查全部合法手。返回的走法已通过另行遍历所证明的胜法加以确认。
  局面的同一性通过 64bit 哈希键判定。
- 由于使用评估函数，请先完成 `isready` 再发送。
- 宣言条件遵循 `EnteringKingRule`，手数上限遵循 `MaxMovesToDraw`。`position ... moves ...` 中的走法用于避免千日手。
- 使用多个线程时，同一局面的结果和走法不一定每次相同。
- 约每 1 秒输出一次 `info time <ms> nodes <n> nps <nps>`。

### 普通对局中的宣言搜索

将 `GameDeclarationThreads` 设为 1 以上时，在带计时的对局中，仅在接近宣言的局面下从 `Threads` 中最多分配该数量的线程用于宣言搜索。
普通搜索至少保留 1 个线程，因此 `Threads=1` 时不会启动。可与 `GameMateThreads` 同时使用，线程不足时优先分配给将死搜索。

启动条件为：走棋方的玉在敌阵内、敌阵内己方棋子达 8 枚以上、点数差距在 5 点以内，且上一手搜索的评估值显示优势在 1500 以上。
若在时限内完成证明，则停止普通搜索并走出该着法，同时输出 `info string game declaration verified: ...`。未能证明时走普通搜索的着法。
已证明的胜法在之后的着法中也会沿用。请以 `startpos` 或手数为 1 的 `sfen` 发送 `position`，并附上全部着法
（若从中途局面开始，则无法统计千日手，因此不会启动）。在 `ponder`、固定深度、固定节点、`NodesTime` 以及 MultiPV 下不会启动。

### 专用评估函数

指定 `DeclarationEvalFile` 后，仅入玉宣言搜索使用另一个评估函数。普通搜索的评估值不变。

- 仅限所用构建能够读取的结构。无法读取时 `isready` 会报错。
- 对于 LayerStacks 评估函数，`LS_BUCKET_MODE` 等 bucket 设置与主搜索共用。设置不匹配时 `isready` 会报错。

## 内存分配诊断

使用 `cargo build --profile production -p rshogi-usi --features allocation-stats` 进行构建（使用专用引擎时请按常规选择对应的 edition 特性）。每次实际搜索都会在任何 `bestmove` 输出之前打印五行 `info string allocation_events`（当新的替代 `go` 命令抑制了前一次搜索的 `bestmove` 时也会打印）。该特性默认禁用。可选依赖 `tracking-allocator` 在 `System` 之上提供了安全的回调 API，其封装层会附加分配元数据，并通过分配、复制再释放的方式处理重新分配。进行耗时测试时请使用常规构建：诊断构建除了增加计数器开销外，还会改变分配器的行为。

报告统计的区间紧接在 `Search::go` 调用之前开始，在其返回之后结束，包含辅助线程的搜索。该区间不包含模型加载、`position`、USI 层的线程创建、诊断信息打印以及 `bestmove` 格式化。命中开局库时不会进入该区间，也不会生成内存分配报告。

| 阶段 | 内存分配调用位置 |
|-------|-----------------------|
| `Setup` | 主线程中位于嵌套作用域之外的 `Search::go`，包括最终结果组装 |
| `Iteration` | 主线程/辅助线程的迭代加深、根节点列表初始化及迭代记录维护 |
| `Tree` | 主线程/辅助线程的根节点搜索及其所有后代节点的搜索，包括根节点/PV 记录维护 |
| `Output` | 公开 PV 的校验/复制、USI info 回调以及最终 info 组装 |
| `Other` | 该区间内进程中所有未归入作用域的工作，包括辅助线程准备与并发协议输入 |

`allocated` 和 `deallocated` 统计的是回调事件，而非单次 `System` API 操作。清零分配会产生一次分配事件；重新分配会产生一次按完整新大小计算的分配事件和一次释放事件。`object_bytes` 累加的是请求的对象大小（不含封装层元数据），而非当前存活内存或净增长量。这些事件计数不能与直接的分配器操作次数直接对比。追踪自程序入口处开始；启用追踪之前所做分配对应的释放不会被报告。分类依据每次调用所处的阶段进行，因此一次释放可能被归入与分配不同的阶段。计数器为进程级全局计数，辅助线程会自行设置各自的作用域；同一进程内的并发搜索会产生统计重叠。绕过 Rust 全局分配器的原生 OS 内存分配不计入统计。core 特性仅提供作用域和计数器，库的使用方必须自行安装用于记录的分配器。对比测试时应使用相同的模型、选项和线程数进行固定深度搜索，并分别保留冷搜索与热搜索的结果。

## TT 的页面分配显示

页面分配信息会输出到紧跟在 `info string` 之后的 JSON 的 `message` 字段中。在 Windows 的 TT 中，通过 `MEM_LARGE_PAGES` 成功分配时会显示 `Large Pages are used.`，尝试分配但回退到常规页时会显示 `Large Pages were attempted; fell back to regular pages (<reason>).`。Windows 下的首次显示发生在初次 `isready` 应用设置之后、`readyok` 之前。

在 Linux/Android 下，`MADV_HUGEPAGE` 请求成功时会显示 `Huge-page hint requested; actual page backing is managed by the OS.`。提示请求并不保证实际使用 huge-page backing。此后仅在页面分配类型发生变化时显示；若仍为同一种回退类型且仅原因发生变化，则省略输出。从带提示的分配切回常规页时，会显示 `The TT now uses regular pages.`。

core 的 `uses_large_pages()` / `Search::tt_uses_large_pages()` 仅表示 Windows 下的显式分配。Linux/Android 下提示请求是否成功，可通过 `huge_page_hint_requested()` / `Search::tt_huge_page_hint_requested()` 确认。

EvalHash 也采用相同格式，在 Windows 下显示 `EvalHash: Large Pages are used.` 或 `EvalHash: Large Pages were attempted; fell back to regular pages (<reason>).`，在 Linux/Android 下显示 `EvalHash: Huge-page hint requested; actual page backing is managed by the OS.`。在报告过页面分配信息之后，若切换为不带提示或 Large Pages 请求的常规页，则会显示 `EvalHash: Regular pages are used.`。当 `EvalHash=0` 且表为空时省略输出。

`EvalHashLargePages=false` 与 `true` 可在同一个二进制文件中切换。在 Windows 下，若一开始就设为 `EvalHashLargePages=false`，则不会尝试分配 Large Pages，而是直接使用常规页，且不输出页面分配信息。更改该选项时会按当前已分配的大小重新分配缓存，调整缓存大小后也会继续保留该设置。初始状态的 EvalHash 会在首次 `isready` 的 `readyok` 之前分配；若省略 `isready`，则紧接在首次 `go` 之前分配，而 Windows 下的页面分配显示自首次 `isready` 起生效。Windows 的 Large Pages 使用非分页内存。在默认大小下，每个进程会尝试分配 256 MiB 的 TT 与 256 MiB 的 EvalHash，稳态下合计 512 MiB。重新分配 TT 时会在释放旧 TT 之前先分配新 TT，因此瞬时峰值占用为旧 TT + 新 TT + EvalHash（默认大小下为 768 MiB）；多进程运行时需要满足各进程合计的总容量。重新分配 EvalHash 时则会先释放旧表，再分配新表。库中的 `EvalHash::new` / `Search::new` / `Search::new_with_eval_hash` 默认使用常规页，仅在显式指定时才请求 Large Pages。`rescore_psv` 等工具的默认行为保持不变。

## mimalloc (`mimalloc`)

`mimalloc` 默认禁用，启用后会将引擎二进制文件的 global allocator 替换为 [mimalloc](https://github.com/microsoft/mimalloc)。由于 `libmimalloc-sys` 需要构建 C 源码，启用时需要 C 编译器。`mimalloc` 0.1.52 / `libmimalloc-sys` 0.1.49 默认构建 mimalloc v3 系列 (3.3.2)。

```bash
# 为 preset edition 添加 mimalloc 并构建
# → 输出至 engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc
```

关于 `--features` 的规范与二进制文件的命名规则，请参阅 [`docs/build.md`](../../docs/build.zh-CN.md)。如果不使用 xtask，请直接在 cargo 中指定。

```bash
cargo build --profile production -p rshogi-usi --no-default-features \
  --features edition-layerstacks-halfka_hm_merged-1536x15x32-none,mimalloc
```

在固定 depth 的搜索（MultiPV 1 和 3）中，已确认结果与默认构建的 nodes / score / bestmove / PV 一致。在带时间限制的搜索中，到达的 depth 可能会因速度差异而有所不同。

由于 `allocation-stats` 也会设置 global allocator，因此二者无法同时指定。库（`rshogi-core`）的 allocator 不会改变。

在 Windows / Ryzen 9 9950X3D2 上，使用同一二进制文件仅切换 allocator 进行 1 线程搜索区间对比（上述版本，4 个局面 × 5 秒 × 64 次搜索，共 4 轮），NPS 变化为 +0.20~+0.42%，cycles/node 变化为 −0.19~−0.36%。尚未在多线程及其他 OS 上进行测量。

## 许可证

GPL-3.0-or-later License

## 参考与影响 / Acknowledgements

本项目参考了将棋引擎 [YaneuraOu](https://github.com/yaneurao/YaneuraOu) 和国际象棋引擎 [Stockfish](https://github.com/official-stockfish/Stockfish)。虽然受其算法和评估思路的启发，但实现与结构均为独立设计。将死搜索（`go mate`）中的 df-pn 参考了 [KomoringHeights](https://github.com/komori-n/KomoringHeights) 的设计（子节点的局部展开、TCA、路径依赖的无强制将死处理）。

### TT 写入诊断 (`tt-write-stats`)

启用 `--features tt-write-stats` 的诊断构建会在实际执行搜索的 `go` 命令结束时输出一行 `info string tt_write_events`。若因命中开局库而跳过搜索，则不会输出。普通构建中该功能处于禁用状态。该输出报告使用共享 TT 的所有 worker 在搜索前后 `ProbeResult::write` 的差值。

- `attempts`: 存储操作次数。对即将写入前重新 load 的 slot 进行分类。
- `empty` / `same_key16` / `different_key16`: 空、已使用且短键一致、已使用且短键不一致。总和为 attempts。
- `payload_accepted` / `payload_retained`: 除 move 外，key/depth/gen/bound/value/eval 的采纳与保留次数。总和为 attempts。重新采纳相同值的情况也计入 accepted。
- `same_key16_same_depth_accepted`: 已使用 slot 中，短键与深度均相同时的采纳次数。
- `move_only_changed` / `unchanged`: 保留 payload 时，move 发生变化与未发生变化的次数。总和为 payload_retained。

由于短键为 16bit，无法区分是 full key 一致还是发生冲突。snapshot 不会同时读取多个统计项。在 core API 中，请在 writer 停止后再读取，并使用 `since` 比较同一个 TT 的 snapshot。`clear` / `resize` 不会重置诊断累计值。无法与另一个 TT 的值计算差值。无法得知是否被并发 writer 覆盖，也无法得知实际保留到最后的 entry 数量。即使是深度较浅的写入，也可能因世代、Exact 或 PV 条件而被采纳，因此不能将 retained 简单视为“浅层 entry 被丢弃”。计数采用每个 TT 独立的固定大小 atomic 数组，在共享写入时会产生竞争与额外开销。进行速度对比时，请使用禁用该 feature 的普通构建。
