<!-- i18n-source: 88650bf3c77eac89bf3e89f9feea483466e58268 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi

用 Rust 编写的将棋引擎及其开发工具集。

[![Crates.io](https://img.shields.io/crates/v/rshogi-core.svg)](https://crates.io/crates/rshogi-core)
[![Documentation](https://docs.rs/rshogi-core/badge.svg)](https://docs.rs/rshogi-core)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg)](LICENSE)

## 从哪里开始阅读

| 使用场景 | 参考章节 |
|---|---|
| 在将棋 GUI 中使用引擎进行对局与局面分析 | [使用 USI 引擎](#使用-usi-引擎) |
| 生成和处理训练数据、通过对局比较棋力、SPSA、整理开局库 | [使用工具](#使用工具) |
| 让引擎在 floodgate 等 CSA 服务器上对局 | [使用 CSA 客户端](#使用-csa-客户端) |
| 将引擎嵌入 Rust 应用或 Web 应用 | [作为库使用](#作为库使用) |

## 特性

### 训练数据、棋力评估与 SPSA 工具

- 支持生成训练数据（`gensfen`）与重新标注评估值（`rescore_psv`）。除了 NNUE 之外，
  重新标注还支持使用外部 USI 引擎或 ONNX 模型（基本 plane 格式与 dlshogi 发布的模型兼容）。同时提供去重、随机打乱等处理工具，
  设计上以处理亿级局面为前提。
- 支持引擎间对局及基于 SPRT（通过序贯检验判断棋力差异的方法）的棋力比较（`tournament`）、
  针对搜索参数和 NNUE 权重的 SPSA（根据对局结果调整参数的方法，`spsa`），
  以及开局库的生成与检查（`book_mine`）。
- NNUE 训练使用独立仓库中的训练器 [tatara](https://github.com/SH11235/tatara)。
  将 tatara 训练并导出的模型指定给 `EvalFile` 即可使用。

### Policy/value 模型的 MCTS 引擎

- 除了 NNUE 引擎外，还提供基于 ONNX policy/value 模型进行搜索的 USI 引擎 `rshogi-dl-usi`。
  推理可在 CPU、CUDA、DirectML 及 TensorRT（FP16）上执行，引擎使用多线程搜索同一棵树。
  支持叶节点与根节点的将死搜索、搜索树复用以及 ponder（[使用方法](#policyvalue-模型引擎)）。
- 模型训练器（PyTorch）位于 [python/rshogi-dl](python/rshogi-dl/README.md)。

### 用单个二进制文件加载不同的评估函数模型

- 支持以 HalfKP、HalfKA、HalfKA_hm 作为输入特征的 NNUE，同时也支持根据局面阶段等切换输出层的
  LayerStacks 结构，以及 PSQT、Threat 和 EffectBucket 扩展。
- 默认的 `edition-universal` 会从模型头部读取结构与维度，因此使用同一个二进制文件即可加载并对比
  不同结构和维度的模型。在比赛或 SPRT 等需要长期使用同一模型的场景下，
  也可以构建固定为特定模型结构的二进制文件（[按 edition 构建](#按-edition-构建)）。
- 支持范围详见 [支持的 NNUE 架构](docs/nnue-supported-architectures.zh-CN.md)。

### 支持外部开局库文件

- 可直接使用文本开局库 `.db`（`YANEURAOU-DB2016`）和二进制开局库 `.ybb`（`YANE-BINBOOK-V1`）。
- 启用 `BookOnTheFly=true` 后，不会将开局库加载到内存中，而是按局面直接从文件查询，
  因此也可以使用超出内存容量的大型开局库。文本格式 `.db` 需按局面（SFEN）字符串顺序排列。
- 支持叠加使用多个开局库文件。若在带编号的小文件中仅写入需要修正着法的局面，
  引擎会在查询原本的大型开局库之前先查询该小文件。
- 使用开局库着法的条件（与最佳着法的评估值差、搜索深度下限）可针对先手和后手分别设置。
  详情请参阅 [rshogi-book 的 README](crates/rshogi-book/README.zh-CN.md)。

### 诘将棋引擎

通过 `go mate` 使用 df-pn（专用于将死的搜索）检查局面是否存在将死，若存在则返回走法序列。
可根据使用需求通过 USI 选项选择搜索方式。

| 使用需求 | 设置 |
|---|---|
| 快速判断是否存在将死（走法序列不一定最短） | 默认（`MateShortest=Off`） |
| 检查大量不存在将死的局面，例如判断对手不作应对时能否从下一手起强制将死 | `MateMode=Speed` |
| 在确认最短的前提下求出诘将棋的解题走法（不计入无用合驹，相同手数下避免余子） | `MateShortest=Tsume` |
| 快速估算诘将棋的解题走法（不确认是否最短） | `MateShortest=Estimate` |
| 求出将所有合驹都计为应手的最短将死路线 | `MateShortest=All` |

`MateMode`（搜索方式）与 `MateShortest`（返回走法序列的求解方式）可以组合指定。
`MateMode` 的默认值 `Power` 优先考虑求解长手数和复杂将死的能力。求解最短将死路线的设置
会比仅检查是否存在将死耗时更多。
设置详情请参阅 [rshogi-usi 的 README](crates/rshogi-usi/README.zh-CN.md#将死搜索-go-mate)。

### 入玉宣言搜索

通过 `go declaration` 搜索无论对手如何应对都能达成入玉宣言胜（或将死）的走法。在普通对局中，用 `GameDeclarationThreads` 分配线程后，
也会在接近宣言的局面下并行搜索，并走出已证明的着法（默认不使用）。
详情请参阅 [rshogi-usi 的 README](crates/rshogi-usi/README.zh-CN.md)。

### 嵌入到 Web 应用

- 引擎核心以 `rshogi-core` 的形式发布在 crates.io 上，也可面向 WebAssembly 构建，
  通过 `wasm-threads` 支持并行搜索。[Ramu Shogi](https://ramu-shogi.sh11235.com/) 正是采用此架构
  在浏览器中进行搜索。
- 提供 `AnalysisSession` API，可从已完成的迭代处恢复已停止的分析。

### CSA 对局服务器与客户端

- 通过 `csa_client` 将 USI 引擎连接到 floodgate 等 CSA 服务器，无需借助 GUI 即可进行连续对局。
- 已在 Cloudflare Workers 上公开部署 CSA 协议对局服务器（`wss://rshogi-csa-server.sh11235.com`）。
  可以指定相同的房间 ID 进行对局，也可以在大厅中等待对手；既可用于在不同机器间让自己的引擎
  进行对局验证，也可用于与其他人的引擎对局。
- 同一套对局服务器也可以作为本地 TCP 服务器运行（[CSA 服务器](docs/csa-server/README.md)）。

### 独有规则（可选）

- **停着权** - 允许跳过 1 手的规则，可用于让子对局或趣味玩法
  （若要在搜索中评估停着权，需启用 `search-pass-rules` feature 进行构建；默认禁用）。

## 构建与使用方法

未提供预编译二进制文件，请在 Rust 环境中自行构建。所需环境请参阅
[构建指南](docs/build.zh-CN.md#前提环境)。

本 workspace 除 USI 引擎外，还包含含有超过 70 个二进制文件的 tools，以及 CSA 服务器和客户端。
运行不带 `-p` 的 `cargo build --release` 会构建上述所有 crate，耗时较长且占用大量磁盘空间。
请使用 `-p` 和 `--bin` 仅构建需要的目标。在 Windows 上，可执行文件会带有 `.exe` 后缀。

由于 `.cargo/config.toml` 中指定了 `target-cpu=native`，构建时会启用当前机器的 SIMD（如 AVX2 等），
因此生成的二进制文件可能无法在指令集不同的其他 CPU 上运行。如需在其他机器上使用，
请在该机器上构建。

### 使用 USI 引擎

```bash
# 对局用（启用最大化 LTO 的 production profile），生成 target/production/rshogi-usi
cargo build --profile production -p rshogi-usi

# 运行验证用（构建较快），生成 target/release/rshogi-usi
cargo build --release -p rshogi-usi
```

将生成的 `rshogi-usi` 作为引擎添加到将棋所或 ShogiGUI 等支持 USI 的 GUI 中。
仓库未附带评估函数文件，请自行准备 NNUE 模型并指定给 `EvalFile`
（若未指定，则会读取引擎工作目录下的 `eval/nn.bin`）。上述两种构建默认均为
`edition-universal`，会在运行时自动识别并加载对应的 NNUE。LayerStacks 模型还需设置分配方式等参数
（[支持的 NNUE 架构](docs/nnue-supported-architectures.zh-CN.md)）。
选项列表见 [rshogi-usi 的 README](crates/rshogi-usi/README.zh-CN.md#usi-选项)。

### 使用工具

用于生成和处理训练数据、通过对局比较棋力、SPSA、整理开局库等的工具位于 `tools` crate 中。
使用方法请参阅 [tools 的 README](crates/tools/README.zh-CN.md) 和 [按用途分类的全部工具列表](crates/tools/docs/tools-reference.md)。

```bash
# 通过 --bin 仅构建需要的工具，生成 target/release/rescore_psv
cargo build --release -p tools --bin rescore_psv
```

运行不带 `--bin` 的 `cargo build --release -p tools` 会构建 tools 中的全部二进制文件。

### 使用 CSA 客户端

```bash
# 生成 target/release/csa_client
cargo build --release -p rshogi-csa-client
```

关于连接 floodgate 以及加入公开对局服务器（使用 `--target production`，通过 `--game-name` 指定计时配置名称，并指定
房间 ID 或选择大厅）的步骤，请参阅 [CSA 客户端](docs/csa-client.zh-CN.md#加入公开实例)。

### 作为库使用

将 `rshogi-core` 添加到 `Cargo.toml` 中。

```toml
[dependencies]
rshogi-core = "0.11"
```

最小搜索示例和 NNUE 加载方式见 [rshogi-core 的 README](crates/rshogi-core/README.zh-CN.md)，API 见
[docs.rs](https://docs.rs/rshogi-core)。面向 WebAssembly 的构建请参阅
[构建指南](docs/build.zh-CN.md#xtask-的-webassembly-target)，恢复已停止的分析请参阅
[局面分析会话](docs/analysis-session.zh-CN.md)。

### 整个 workspace（开发用）

```bash
# 构建所有 crate（USI 引擎会在运行时自动识别并加载对应的 NNUE）
cargo build --release

# 运行测试
cargo test
```

### 按 edition 构建

如果需要按 NNUE 结构分别构建二进制文件并统一放在 `engines/` 中管理（如用于 selfplay / SPRT / tournament 等），
可以使用 `cargo xtask` 为每个 preset edition 构建独立的二进制文件。

```bash
# 列出可用的 preset edition
cargo xtask list-editions

# 构建指定的 preset（输出至 engines/rshogi-usi-<edition> 并记录 .meta.toml）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# 一次性构建多个 preset
cargo xtask build --edition X,Y
cargo xtask build --all-presets

# 在 edition 之外额外指定 feature（输出至 engines/rshogi-usi-<edition>+mimalloc）
cargo xtask build --edition X --features mimalloc

# 列出 engines/ 下的二进制文件（显示 preset / commit / age / status）
cargo xtask list-binaries
```

详情请参阅 [`docs/build.md`](docs/build.zh-CN.md)。
面向维护者的 crates.io publish、engine tag 和 GitHub Release 流程见 [RELEASING.md](RELEASING.md)。

## Policy/value 模型引擎

基于 ONNX policy/value 模型的 MCTS 引擎可通过 [rshogi-dl-usi](crates/rshogi-dl-usi/README.zh-CN.md) 运行。推理部分位于 [rshogi-dl](crates/rshogi-dl/README.zh-CN.md)，搜索部分位于 [rshogi-mcts](crates/rshogi-mcts/README.zh-CN.md)。其模型格式与 NNUE 不同。

## Crate 结构

```
crates/
├── rshogi-core/                # 引擎核心库（发布于 crates.io）
├── rshogi-usi/                 # USI 引擎可执行文件
├── rshogi-book/                # 开局库文件的读取与查询
├── rshogi-book-file/           # 大型开局库文件的部分读取、搜索、截取与合并
├── rshogi-csa/                 # CSA 格式棋谱解析及向 USI 的转换
├── rshogi-csa-client/          # 将 USI 引擎连接到 CSA 服务器的客户端
├── rshogi-csa-server/          # CSA 对局服务器的对局处理（与通信方式无关的部分）
├── rshogi-csa-server-tcp/      # CSA 服务器的 TCP 版
├── rshogi-csa-server-workers/  # CSA 服务器的 Cloudflare Workers 版
├── rshogi-notation/             # 日语着法记谱（KIF、KI2）与 BOD
├── rshogi-dl/                  # policy/value 模型的输入与 ONNX 推理
├── rshogi-mcts/                # policy/value 模型的 MCTS 搜索
├── rshogi-dl-usi/              # policy/value 模型的 USI 引擎可执行文件
├── tools/                      # 对局评估、训练数据、开局库、性能测试工具集
└── xtask/                      # 按 edition 构建并输出至 engines/
```

## 使用本引擎的应用

- [Ramu Shogi](https://ramu-shogi.sh11235.com/) - 一款 Web 将棋应用，可加载本地 NNUE 评估函数
  用于对局和局面分析，同时支持观战 CSA 服务器对局以及浏览棋谱等功能。

## 赛事成绩

- 第 7 届世界将棋 AI 电龙战正赛 (2026-11)：以“Ramu Shogi”名义参赛，获决赛循环赛第 3 名（10 胜 8 负）。
  [赛后回顾](https://sh11235.com/articles/denryusen7/)

## 参考与影响

本项目参考了将棋引擎 [YaneuraOu](https://github.com/yaneurao/YaneuraOu) 以及国际象棋引擎 [Stockfish](https://github.com/official-stockfish/Stockfish)。

## 支持开发

您可以通过 [GitHub Sponsors](https://github.com/sponsors/SH11235) 支持本项目的开发。选择“レシピ”（配方）档位后，可以访问记录评估函数训练条件与对局结果的私有仓库，
以及 NNUE Lab 上的[赞助者实验记录](https://nnue-lab.sh11235.com/sponsor)（训练曲线与对局结果）。这些内容为日语。

公开赞助者（按字母顺序）：[ishidakei](https://github.com/ishidakei)、[yaneurao](https://github.com/yaneurao)

## 许可证

GPL-3.0-or-later License - 详情请参阅 [LICENSE](LICENSE)。
