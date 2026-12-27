<!-- i18n-source: e041ec2522cce76724714bfa8e3fe67c2e3d1a9e -->
[日本語](build.md) | [English](build.en.md) | **简体中文** | [繁體中文](build.zh-TW.md)

# 构建指南

本文介绍了 rshogi-usi 二进制文件的构建步骤，以及用于管理多个 NNUE 架构二进制文件的 `cargo xtask` 工作流。
关于 crates.io 及引擎 release 的发布步骤，请参阅 [RELEASING.md](../RELEASING.md)。

## 目录

- [前提环境](#前提环境)
- [典型工作流](#典型工作流)
- [preset edition 的选择方法](#preset-edition-的选择方法)
- [cargo xtask 参考](#cargo-xtask-参考)
- [构建 manifest](#构建-manifest)
- [xtask 的 WebAssembly target](#xtask-的-webassembly-target)
- [构建 profile 的选用](#构建-profile-的选用)
- [与现有构建脚本的关系](#与现有构建脚本的关系)

## 前提环境

- Rust toolchain（stable，以 `rust-toolchain.toml` 中的指定为准）
- Linux / macOS / Windows。在 x86_64 平台的 Windows / Linux 上，由于 `.cargo/config.toml` 中配置了 `target-cpu=native`，构建时会使用适配当前构建机 CPU 的指令集。如需分发到其他机器，请使用适配目标运行 CPU 的配置进行构建。并行搜索不强制要求 AVX2。
- NNUE 模型需另行准备（启动时通过 `setoption name EvalFile value <path>` 指定）
- 运行 **LayerStack (LS) 系列 preset**（`edition-layerstacks*` 以及 `edition-universal`）时，需显式指定与模型匹配的 bucket routing。对于 `progresskpabs` 模型，请指定以下选项：`setoption name LS_BUCKET_MODE value progresskpabs`、`setoption name LS_PROGRESS_BUCKETS value <训练时的 bucket 数>`、`setoption name LS_PROGRESS_COEFF value <progress.bin path>`（bucket 数为 1 时无需指定）。对于根据双方玉将的相对段选择 9 个 bucket 的模型，仅需指定 `setoption name LS_BUCKET_MODE value kingrank9`，保持 `LS_PROGRESS_BUCKETS=0` 且不指定 `LS_PROGRESS_COEFF`。是否需要配置 routing 与是否启用 `nnue-progress-diff` feature 无关。HalfKX 单一 preset（`edition-halfkp-*` / `edition-halfka_hm_merged-*` 等）不经过 LS 路径，因此无需这些设置。请将模型放置在 `$SHOGI_DATA/nnue/`，将进度系数放置在 `$SHOGI_DATA/progress/`。包括 `progresskpabsq16` 在内的各方式差异及配置条件，请参阅 [NNUE 支持表](nnue-supported-architectures.zh-CN.md#分桶方式的设置)。

## 典型工作流

### 开发与调试构建（单个二进制文件）

```bash
# 默认为 edition-universal（全架构 runtime dispatch）
cargo build --release

# 单元测试
cargo test
```

CI 的 `test` job 使用 [cargo-nextest](https://nexte.st/) 运行测试（使用 `ci-test` profile）。在本地也可以使用相同的 runner 运行。由于 nextest 不包含 doctest，因此需要单独执行。

```bash
cargo install cargo-nextest --locked
cargo nextest run --workspace
cargo test --workspace --doc
```

`cargo build --release` 会生成 `target/release/rshogi-usi`（Windows 下为 `.exe`）。请注意，这是工作区中的二进制文件，重新构建其他 preset 时会被覆盖。

### CI 与依赖审计

`Rust CI` 会在 pull request 时，以及向 `main` push 包含 Rust 源码、Cargo 配置、`rust-toolchain.toml` 等改动的提交时运行验证。`Security Audit` 通过 `cargo audit --deny warnings` 检查依赖项，且每天 03:17 UTC 也会在默认分支上单独运行。定时审计使用独立于常规构建和测试的并发槽位，能够检测出未发生变更的依赖项所新增的安全公告。

可通过以下命令检查受追踪文件（tracked file）中是否包含环境特定路径，并运行其正常用例与失败用例测试。在 Windows 上，请使用与原生 Git 处于同一环境的 Git Bash。

```bash
bash scripts/check-tracked-abs-paths.sh
bash scripts/test-check-tracked-abs-paths.sh
```

检查范围为 `check-tracked-abs-paths.sh` 中定义的根路径，不包含未追踪文件（untracked file）。当无法启动 Git、无法确定仓库或无法读取 index 时，也会以非零状态码退出。

### 需要保留多个架构二进制文件的场景（selfplay / SPRT / tournament）

使用 `cargo xtask` 可按 preset 分别命名并输出到 `engines/` 目录下：

```bash
# 查看可用的 preset
cargo xtask list-editions

# 构建单个 preset（输出到 engines/rshogi-usi-<preset>）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# 依次构建多个 preset（逗号分隔或多次指定 --edition）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt,layerstacks-halfka_hm_merged-1536x15x32-threat
cargo xtask build --edition X --edition Y

# 构建 list-editions 列出的所有 preset
cargo xtask build --all-presets

# 添加与 Edition 维度正交的 opt-in feature（输出到 engines/rshogi-usi-<preset>+mimalloc）
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc

# 以表格形式列出 engines/ 下的二进制文件及 manifest
cargo xtask list-binaries
```

构建完成后，会在每个二进制文件旁生成 `<binary>.meta.toml`（记录 commit hash / profile / built_at / rustc 等信息，便于后续追溯）。

## preset edition 的选择方法

preset edition 是用于唯一确定网络架构 + LayerStack 配置 + activation 的构建目标，由 5 个类别 × 多个具体 preset 构成。

| 类别 | 用途 | preset 名称示例 | 包含的 arch |
|---|---|---|---|
| **universal** | 应用 / 开发、文件头驱动的动态推理 | `edition-universal` | HalfKX / LS、全部 5 种 FT、任意维度 |
| **HalfKX family** | 对旧 NNUE 系列（HalfKP / HalfKa\*）进行 dispatch | `edition-halfkx`, `edition-halfkx-any` | HalfKX 全部 variant |
| **HalfKX specific** | HalfKX 单一架构专用 | `edition-halfkp-crelu`, `edition-halfka_hm_merged-screlu` | 固定单一架构 |
| **LayerStack family** | 对 LS 全部 FT / size / ext 进行 dispatch | `edition-layerstacks`, `edition-layerstacks-any-any-any` | 构建中包含的 LS 配置 |
| **LayerStack specific** | LS 单一配置专用，用于 tournament | `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt` 等 | 固定单一配置 |

### 如何选择（典型场景）

| 情况 | 选择的 preset | 原因 |
|---|---|---|
| 直接用 `cargo build` 没有问题 | `edition-universal`（= default） | 运行时根据所支持的模型动态配置 |
| 想用同一个 NNUE 模型跑 SPRT / selfplay | specific preset（例如 `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt`） | 针对模型配置的专用构建 |
| 想在多个 HalfKX 系列模型间切换试用 | `edition-halfkx-any` | 单个二进制文件即可覆盖包含 activation 在内的全部 HalfKX |
| 想在不同 size 的 LS 系列之间切换 | `edition-layerstacks-any-any-any` | 对 size / ext 进行 runtime dispatch |
| 想一次性验证全部 arch / 任意 size 的运行情况 | `edition-universal` | 通过文件头驱动，将受支持的 family 整合到单个二进制文件中 |

`edition-universal` 的通用实现会根据 HalfKX 和 LayerStacks 的维度动态配置缓冲区和 dense layer。HalfKX 优先匹配已知的 payload 大小，未匹配时使用文件头中的维度。LayerStacks 则使用文件头中的维度。因此，无需每增加一种新维度就新增 Cargo feature 和二进制文件。支持 HalfKP / HalfKaSplit / HalfKaMerged / HalfKaHmSplit / HalfKaHmMerged、HalfKX 的 CReLU / SCReLU / PairwiseCReLU、LayerStacks 的 PSQT / Threat profile 0 / EffectBucket，以及 KingRank9 / ProgressKPAbs / ProgressKPAbsQ16 bucket mode。维度范围和格式限制请参阅 [NNUE 支持表](nnue-supported-architectures.zh-CN.md)。

在静态 slot 共存的构建中，对于匹配对应 FT 和维度的无扩展网络，会使用静态实现加载。当使用 PSQT、Threat、effect bucket、指定 `ls_bucket=`、prepacked、architecture override 或启用 `nnue-progress-diff` 时，则会使用通用实现。可通过 rshogi-usi 加载日志中的 `NNUE LayerStack implementation=static|dynamic` 确认当前使用的实现。

另一方面，family / specific preset 仍沿用原有的 const-generic 实现。在比赛、selfplay、SPRT 等长时间使用同一模型的场景下，请选择可以获得 SIMD 优化并消除 dispatch 开销的 specific preset。universal 的目标是模型兼容性与分发体积，而非替代固定 edition。

### 命名规则

preset 名称格式为 `edition-{arch_class}-{slots...}`：

- HalfKP：`edition-halfkp-{activation}`
- HalfKa\*（4 种 variant）：`edition-{arch}-{activation}`
- LayerStack：`edition-layerstacks-{ft}-{size}-{ext}`
- HalfKX family alias：`edition-halfkx` / `edition-halfkx-any`
- LS family alias：`edition-layerstacks[-any-any-any]`
- universal：`edition-universal`

LayerStacks 的 `{size}` 与 Cargo feature `layerstacks-{size}` 中间的数字表示去除 shortcut 后 `fc_0` 的激活输出数量。例如 `2304x15x64` 的 `fc_0` 有 15 个激活输出和 1 个 shortcut，NNUE 文件头中的 `l2` 则是输出总数 `16`。

### slot 值的语义

| slot 值 | 含义 |
|---|---|
| 具体值（`1536x15x32`、`psqt`、`crelu`、`halfka_hm_merged` 等） | 编译期固定，不支持该值以外的配置 |
| `none`（仅限 ext slot） | **显式**表示无扩展（区别于省略） |
| `any` | runtime dispatch，构建中包含该维度的所有候选项 |

| slot 类型 | 具体值 | `none` | `any` |
|---|---|:---:|:---:|
| activation (HalfKX) | `crelu` / `screlu` / `pairwise` | ✗ | ✓ |
| ft (LS / HalfKX 通用) | `halfkp` / `halfka_split` / `halfka_merged` / `halfka_hm_split` / `halfka_hm_merged` | ✗ | ✓ |
| size (LS) | 从[受支持的 11 种配置](nnue-supported-architectures.zh-CN.md#layerstacks)中选择 | ✗ | ✓ |
| ext (LS) | `psqt` / `threat` / `psqt_threat` / `threat256` / `threat512` / `threat768` / `threat_symdedup` / `threat512_symdedup` / `threat512_center_symdedup` / `threat512_compact_symdedup` / `threat512_compact_direct` | ✓ | ✓ |

- 除 alias `edition-halfkx` / `edition-layerstacks` 外，不可省略 slot。需要 dispatch 所有候选项时，请填写 `any`。
- ext slot 仅启用所列出的扩展，未列出的扩展均关闭。多个扩展按字母顺序用 `_` 连接（`psqt_threat`）。
- `threat256` 是在 1536x15x64 中使用 256 列 Threat 的静态 edition。
- `threat512` 是在 1024x15x64 / 1536x15x32 / 1536x15x64 / 2304x15x64 中使用 512 列 Threat 的静态 edition。`threat768` 在 1024x15x64 / 1536x15x64 / 2304x15x64 中使用 768 列 Threat。格式与转换请参阅 [`resize_nnue_threat`](../crates/tools/docs/resize_nnue_threat.md)。
- `edition-halfkx` 是 `edition-halfkx-any` 的简写，`edition-layerstacks` 是 `edition-layerstacks-any-any-any` 的简写。可通过 `cargo xtask list-editions` 查看可用的 preset。
- slot 之间使用 `-` 分隔，slot 内的复合词使用 `_` 连接（与 tatara 的 `halfka-hm-merged` 相同的架构写作 `halfka_hm_merged`）。

## cargo xtask 参考

### `cargo xtask build`

构建 preset edition 并存放到 `engines/` 目录下。

```
cargo xtask build [--edition <preset>[,<preset>...]] [--all-presets]
                  [--profile <name>] [--features <name>[,<name>...]] [--target <WASM target>]
```

- `--edition <name>` : preset edition（可省略 `edition-` 前缀）。支持指定多个（用逗号分隔，或多次传入 `--edition`）。
- `--target <target>` : `wasm32-wasip1` / `wasm32-unknown-unknown`。省略时为 native。相关标志与输出文件名请参阅[WASM target 的步骤](#xtask-的-webassembly-target)。
- `--all-presets`    : 按顺序构建 `list-editions` 中的所有 preset。与 `--edition` 互斥。
- `--profile <name>` : cargo profile。默认值为 `production`（LTO=fat、Full LTO、单个 codegen unit）。`release` 用于开发迭代（thin LTO），`profiling` 为附带详细调试信息的 release，`production-profiling` 是在 production 优化条件基础上附带行号信息的分析用 profile。`dev` 为 cargo 默认的 debug 构建。
- `--features <name>` : 在 edition 基础上额外启用的 rshogi-usi opt-in feature。支持指定多个（用逗号分隔，或多次传入 `--features`）。会应用于本次构建的所有 edition（也可与 `--all-presets` 同时使用）。详情请参阅下方的“追加 feature”。

构建完成后，会成对生成 `engines/rshogi-usi-<edition slug>` 和 `<binary>.meta.toml`。

#### 追加 feature（`--features`）

将与 Edition 维度正交的 opt-in feature（`mimalloc` / `prepacked-nnue` / `search-stats` / `nnue-stats` / `tt-trace` / `diagnostics` / `allocation-stats` / `tt-write-stats` 等）叠加到 preset edition 上进行构建。可指定的名称定义在 `crates/rshogi-usi/Cargo.toml` 的 `[features]` 中，以下情况会被拒绝：

- rshogi-usi 中不存在的名称
- `default`（xtask 会通过 `--no-default-features` 将 edition 固定为 1 个）
- `edition-*`（edition 应通过 `--edition` 指定）
- edition 的组成部分：rshogi-core 中任意 preset edition 所包含的 feature（`mode-*` / `layerstack-arch` / `ft-*` / `layerstacks-<dims>` / `nnue-psqt` / `nnue-threat` / `nnue-effect-bucket` / `nnue-progress-diff` 等）。为避免构建出 edition 名称与实际配置不符的二进制文件，请通过 `--edition` 选择对应的 preset
- NNUE 结构所属的 family：以 `threat-profile-*` / `threat-width-*` / `effect-bucket-*` 开头的名称，无论是否已包含在 preset 中，都会按整个 family 拒绝（因为会改变 Threat 维度或 EffectBucket 的形态，只能通过 edition 选择；同时也能防止因新增 preset 而改变可接受的名称范围）

feature 之间的互斥关系（如 `mimalloc` 与 `allocation-stats` 等）不会由 xtask 检查，而是留到 cargo build 时报错检出。

`use-lazy-evaluate` 在 TT hit 时的非 PV 节点中不重新评估 NNUE，而是复用 TT 中的评估值。由于置换表冲突时使用其他局面的评估值会改变搜索树，因此启用与禁用时的搜索节点数和着法可能不同。Cargo 的默认构建和 `cargo xtask build` 均启用该功能。xtask 仍接受显式的 `--features use-lazy-evaluate`。若使用 Cargo 的 `--no-default-features`，请同时指定 edition 和 `use-lazy-evaluate` 来启用它。在复用 TT 评估值的节点中，与 EvalHash hit 一样不更新 NNUE 累加器，后续需要评估的后代节点会从已计算的祖先节点进行增量更新或执行 refresh。对于祖先回溯范围仅限于父节点的 threat / HalfKX 系列网络，refresh 次数会相应增加。progresskpabs 的 bucket 也会在该后代节点中根据全部棋子重新计算。

#### 嵌入 SPSA 参数值

在构建时将 `.params` 文件的绝对路径传入环境变量 `RSHOGI_EMBED_SPSA_PARAMS`，即可将其中的参数值作为搜索默认值嵌入可执行文件。这样无需附带 `.params` 文件，即可分发使用调优后参数运行的可执行文件。

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset>
```

- 启动时生效，并将搜索常量作为固定值处理。用于调参的 `SPSA_*` / `SPSA_NET_*` 不会通过 `usi` 声明（不会出现在 GUI 的设置界面中，GUI 也不会回传默认值覆盖已嵌入的值）。通过 `setoption` 指定名称仍可覆盖，也可以通过 `engine_options.txt` 固定。由 `SPSAParamsFile` 指定的文件或同目录下的 `spsa.params` 也会在此基础上叠加加载。
- rshogi 的工具（`spsa`、`tournament` 等）仅向 `usi` 声明过的选项发送 `setoption`，因此 `--usi-option SPSA_*=...` 不会传递给已嵌入参数的可执行文件。如果待调优的常量未被声明，`spsa` 会报错中止。进行调参或修改常量进行对局时，请使用未嵌入参数的构建。
- 构建时会将参数值转换为数值嵌入，可执行文件中不会保留 `.params` 的文本内容。
- 启动时会向标准输出写入 `info string SPSA params embedded: N parameters (clamped: M)`，其中 M 是因超出范围而被截断的值的数量。遇到未知名称的行时会发出警告。如果指定的文件中没有任何参数值行，构建将中止。
- 由于嵌入的参数值会影响运行结果，`rshogi-usi --source-version` 末尾会附加 `+embedded-spsa-<内容 hash>`（仅在 git 工作树中构建且能获取源码 ID 时生效；若无法获取，则与其他 feature 一样显示为 `unknown`）。
- 相对路径会以 build script 的工作目录（crate 目录）为基准进行解析，容易与预期不符，因此仅接受绝对路径。

#### 固定搜索参数以提高速度（`fixed-search-params`）

嵌入 SPSA 参数值时加上 `fixed-search-params`，搜索中读取的参数会成为编译期常量。参数值相同时搜索结果不变，速度更快：单线程 NPS 提高了约 3%（在 Ryzen 9 9955HX、AVX-512 上对一种 PGO + BOLT 配置的测量）。默认禁用。

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset> --features fixed-search-params
```

- 必须指定 `RSHOGI_EMBED_SPSA_PARAMS`，否则构建会中止。参数值的解释方式与上一节相同。
- 启动后无法更改参数。如果通过 `setoption`、`SPSAParamsFile`、同目录下的 `spsa.params` 或 `engine_options.txt` 指定了与嵌入值不同的值，则不会应用，并输出 `info string Warning: ... this build has fixed search parameters`。值相同时不输出任何信息。
- 不能用于调参（SPSA）或修改参数的对局。`SPSA_NET_*`（评估函数权重的修正）仍可更改。
- `rshogi-usi --source-version` 中除嵌入值的 hash 外，还会附加 `fixed-search-params`。

#### 更改引擎名称

在构建时传入环境变量 `RSHOGI_ENGINE_NAME`，可以更改响应 `usi` 时返回的引擎名称（`id name`）。未指定时默认为 `RAMU`。当需要在同一个 GUI 中注册不同规模评估函数的可执行文件时，可用于加以区分。

```bash
RSHOGI_ENGINE_NAME="RAMU 2304" cargo xtask build --edition <preset>
```

- 首尾空白字符会被去除。如果名称中包含换行等控制字符（包括位于首尾的控制字符），构建将中止。
- 名称会按 UTF-8 原样输出，部分 GUI 在显示日语等非 ASCII 字符时可能会出现乱码，建议使用 ASCII 名称。
- 引擎名称不影响搜索结果，因此不会包含在 `--source-version` 中。

#### 命名规则

- native：`engines/rshogi-usi-<edition slug>[+<feature>...][.exe]`
- WASM：`engines/rshogi-usi-<edition slug>[+<feature>...]--<target>.wasm`

- `<edition slug>` = 从 preset edition 中去掉 `edition-` 前缀后的部分
- `+<feature>` = 通过 `--features` 追加的 feature。由于按名称排序并去重后再拼接，无论指定顺序如何，相同配置都会生成相同的名称；若未追加则不附加任何内容。因为 Edition 名称用 `-` 分隔各个 slot、用 `_` 连接 slot 内的复合词，且 feature 名称中也包含 `-`，所以采用与三者都不冲突的 `+` 作为分隔符
- native 构建在 Windows 上会附加 `.exe` 扩展名（Linux/macOS 上无扩展名）。WASM 无论宿主机平台如何，扩展名均为 `.wasm`

示例：
```
edition=edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt

edition=edition-layerstacks-halfka_hm_merged-1536x15x32-none, features=search-stats,mimalloc
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc+search-stats
```

### `cargo xtask list-editions`

从 rshogi-core 的 Cargo.toml 中提取并列出 `edition-*` preset，也可用于查看新添加的 preset。

```bash
$ cargo xtask list-editions
edition-halfka_hm_merged-screlu
edition-halfkp-crelu
edition-halfkx
edition-halfkx-any
edition-layerstacks
edition-layerstacks-any-any-any
edition-layerstacks-halfka_hm_merged-1536x15x32-none
edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
...
edition-universal
```

### `cargo xtask list-binaries`

结合 manifest 格式化显示 `engines/` 目录下的二进制文件。以下 commit ID 仅作示例。

```bash
$ cargo xtask list-binaries
BINARY                                            EDITION                                        PROFILE     COMMIT    AGE  SIZE    STATUS
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt    edition-layerstacks-halfka_hm_merged-1536x15x32-psqt    production  0123abcd  2h   2.9 MB  current
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-threat  edition-layerstacks-halfka_hm_merged-1536x15x32-threat  production  4567cdef  5d   2.8 MB  stale
```

STATUS 列：

| 值 | 含义 |
|---|---|
| `current` | manifest 中记录的 commit 与 HEAD 一致 |
| `stale`   | 由不同于 HEAD 的 commit 构建（较旧） |
| `dirty`   | 记录 manifest 时工作树处于 dirty 状态 |
| `(no manifest)` | 并非通过 xtask 构建的二进制文件（缺少 `.meta.toml`，例如用户手动放置的文件） |
| `(manifest broken)` | 存在 `.meta.toml` 但解析失败（同时会向 stderr 输出警告） |

## 构建 manifest

通过 xtask 构建时，会在同目录下写入 `engines/<binary>.meta.toml`。该 manifest 用于事后追溯“该二进制文件对应哪个 commit / profile”。

示例（commit ID 仅作示例）：
```toml
schema_version = 1
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-psqt"
profile = "production"
commit = "0123abcd4567efab89abcdef0123456789abcdef"
commit_dirty = false
built_at = "2026-05-24T22:30:00+09:00"
rustc = "rustc 1.85.0 (abc 2026-01-01)"
binary = "rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt"
```

仅在使用 `--features` 构建时，才会在 `edition` 之后写入 `features`（未追加 feature 的构建会省略整个字段，内容与上例相同）：

```toml
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-none"
features = ["mimalloc"]
```

若追加了 feature，`cargo xtask list-binaries` 的 EDITION 列也会采用与二进制文件名相同的 `<edition>+<feature>` 格式显示。

指定 `--target` 时，还会记录 `target = "wasm32-wasip1"` 等字段。native 构建会省略该字段，旧版 manifest 在读取时则按无 target 处理。

旧版 v1 manifest（包含 `flavor` 字段）也能被 `cargo xtask list-binaries` 正常读取而不会解析失败（利用 serde 默认静默忽略未知字段的行为）。

| 字段 | 说明 |
|---|---|
| `schema_version` | manifest schema 版本（当前为 1） |
| `edition` | 构建所用 preset edition 的正式名称 |
| `features` | 通过 `--features` 追加的 feature（已排序并去重）。若未追加则省略该字段 |
| `profile` | cargo profile 名称 |
| `commit` | `git rev-parse HEAD` 的结果。获取失败时记为 `"unknown"` 并向 stderr 输出警告 |
| `commit_dirty` | 构建时 `git status --porcelain` 输出是否非空 |
| `built_at` | 构建完成时间（本地时区，RFC3339） |
| `rustc` | `rustc --version` 的输出。获取失败时记为 `"unknown"` 并向 stderr 输出警告 |
| `binary` | 同目录下二进制文件的文件名 |

manifest 用于 selfplay / SPRT 后的事后核查（如“跑出 Elo +93 的二进制文件对应哪个 commit？”“是不是 dirty build？”）。

## 构建 profile 的选用

`Cargo.toml` 中已定义的 profile：

| profile | 用途 | 配置 |
|---|---|---|
| `dev` (default) | 调试 / 单元测试 | `opt-level=1`、`target/debug/` |
| `release` | 开发迭代、轻量性能对比 | `opt-level=3`、thin LTO、`target/release/` |
| `profiling` | 性能测量（release + 调试信息） | release + 保留调试信息 |
| `production` | 生产部署 / 公平 NPS 对比 | Full LTO、codegen_units=1、`panic=abort`、`target/production/` |
| `production-profiling` | 在 production 条件下映射源码行号 | 继承 production、`debug="line-tables-only"`、`strip="none"` |

若要在生产条件下将热点映射到源码行，可按如下方式构建：

```bash
cargo run --release -p xtask -- build \
  --edition layerstacks-halfka_hm_merged-1536x15x32-none \
  --profile production-profiling
```

该 profile 仅保留行号信息，并不用于提供详细的变量和类型调试信息。Windows MSVC 会将对应的 PDB 保留在 `target/production-profiling/` 中。xtask 只会将可执行文件和 manifest 复制到 `engines/`，不包含 PDB。在重新构建并覆盖文件之前，请将待分析的可执行文件与对应的 PDB 一并备份。在其他位置分析二进制文件时，也需要准备好同一次构建生成的 PDB。由于调试信息可能会改变代码布局，生成的二进制文件和运行速度未必与 production 完全一致。进行速度的 A/B 对比时，请确保两侧使用相同的 profile，不要与分析用构建混用。

xtask 的 `--profile` 默认值为 `production`。进行 SPRT 等棋力对比时，请统一使用相同的 profile。

PGO 构建请参阅 `scripts/build_pgo.sh`（目标提升 NPS +6-7%，用于正式测试前的最后冲刺）。

## 与现有构建脚本的关系

- `scripts/build_pgo.sh`：整合了 profile-generate → benchmark → profile-use → build 流程。
  PGO 构建不在 xtask 的集成范围内，请直接执行 `bash scripts/build_pgo.sh --verify`。
- `scripts/build_*.sh`：临时构建脚本只需直接指定可读的 atomic feature 名称
  （`layerstack-arch` / `layerstacks-*` / `nnue-psqt` / `nnue-threat`）即可运行。

虽然也支持直接执行 `cargo build --features <atomic feature>`，
但建议新用户通过 preset edition（`cargo xtask build --edition <name>`）进行构建。

tools（`rescore_psv`、`gensfen` 等直接调用 rshogi-core 的 NNUE 评估与搜索的工具）也可以
通过 `--no-default-features` 配合 atomic feature 仅构建单一配置，速度比默认构建更快。具体步骤请参阅
[rescore_psv 的单一配置构建](../crates/tools/docs/rescore_psv.md#単一構成の-build)。

## L2=64 的 LayerStacks

`layerstacks-halfka_hm_merged-3072x15x64-none`、
`layerstacks-halfka_hm_merged-2304x15x64-none`、
`layerstacks-halfka_hm_merged-1536x15x64-none`、
`layerstacks-halfka_hm_merged-1024x15x64-none` 是 L1 层输出为 16、L2 层输出为 64（文件头中的 `l2=16,l3=64`）的专用 edition。
请选择 FT 宽度和 L2 宽度均与模型一致的 edition。
`edition-universal` 会从文件头读取维度，同时支持 L2=32 / 64。

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-3072x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1024x15x64-none --profile production
```

对于带有 Threat 的网络，请选择与 FT 宽度及文件头中的 `ThreatWidth` 相匹配的 edition。
“全宽”一行适用于省略 `ThreatWidth`，或显式指定其等于 FT 宽度的情况。
本节列出的 FT 宽度为 1536、2304、3072 的 edition 均包含 `nnue-progress-diff`。

| FT 宽度 | Threat 宽度 | edition |
|---:|---:|---|
| 1024 | 全宽 | `layerstacks-halfka_hm_merged-1024x15x64-threat` |
| 1024 | 512 | `layerstacks-halfka_hm_merged-1024x15x64-threat512` |
| 1024 | 768 | `layerstacks-halfka_hm_merged-1024x15x64-threat768` |
| 1536 | 全宽 | `layerstacks-halfka_hm_merged-1536x15x64-threat` |
| 1536 | 256 | `layerstacks-halfka_hm_merged-1536x15x64-threat256` |
| 1536 | 512 | `layerstacks-halfka_hm_merged-1536x15x64-threat512` |
| 1536 | 768 | `layerstacks-halfka_hm_merged-1536x15x64-threat768` |
| 2304 | 全宽 | `layerstacks-halfka_hm_merged-2304x15x64-threat` |
| 2304 | 512 | `layerstacks-halfka_hm_merged-2304x15x64-threat512` |
| 2304 | 768 | `layerstacks-halfka_hm_merged-2304x15x64-threat768` |

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat512 --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-threat768 --profile production
```

在 AVX2 及以上环境中，L2 层输出为 32 的专用路径使用宽度为 32 的融合输出内核。输出为 64 时，会将激活与输出层的内积计算融合：若启用了 AVX512BW，则一次性处理 64 个元素；若支持 VNNI，则使用 4 项乘加指令。在其他 AVX2 环境中，则每次处理 32 个元素，最后仅做一次水平求和。每次评估均不进行堆内存分配。

## LayerStacks-DenseConcat

LayerStacks-DenseConcat 会对 `fc_0` 的全部 16 个输出进行激活，并将 160 个元素传入 `fc_2`。

对于文件头包含 `Head=DenseConcat,` 的模型，请使用与 FT 类型、FT 宽度和 Threat 宽度相匹配的固定 edition。
HalfKaMerged 仅提供 FT 宽度 1024 / 1536 且 Threat 512 的 preset，其余 preset 均用于 HalfKaHmMerged。
所有配置均包含 `nnue-progress-diff`。

| Threat | 1024-16-64 的 xtask preset | 1536-16-64 的 xtask preset | 2304-16-64 的 xtask preset |
|---|---|---|---|
| 无 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-none` |
| 全宽 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat` |
| 256 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat256` | — |
| 512 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat512` |
| 768 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat768` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat768` |

对于带有 `PinnedPieces=1` 的 full Threat 模型，请指定对应的静态 Threat edition 和 `king-features`。
1536×16×64、Threat 宽度为 512 时，使用 `--no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512,king-features`。

FT 宽度为 768、Threat 部分宽度为 256 时，使用 `layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256`。
若要对 `ThreatProfile=10` 的模型逐局面重新计算，请在静态 Threat edition 的基础上添加 `threat-refresh`。
例如，FT 宽度为 768、Threat 部分宽度为 256 时，可使用 `cargo build --release -p rshogi-usi --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256,threat-refresh` 进行构建。
该配置可加载 `Threat=96320` 以及带有受保护标记的 `Threat=192640,ThreatDefended=1`。

FT 宽度为 4096 / 6144 / 8192 / 12288 的 xtask preset 名称为 `layerstacks-dense-concat-halfka_hm_merged-<FT宽度>x16x64-<后缀>`。

| FT 宽度 | 无 Threat | 全宽 Threat | 部分宽度 Threat |
|---|---|---|---|
| 4096 | `none` | `threat` | — |
| 6144 | `none` | `threat` | `threat3072` |
| 8192 | `none` | `threat` | `threat2816` |
| 12288 | `none` | `threat` | — |

对于部分宽度的 Threat，在每个视角下，会将 Threat 值加到 FT 前后两半的起始列，各占指定宽度的一半列数。
在启用 AVX-512 VNNI 的构建，以及启用 AVX2 且未启用 AVX-512 的构建中，Threat 与 FT 的相加会在 FT 输出变换中以 SIMD 一并完成；在其他构建中，则在变换之前逐元素相加。
对于 12288 全宽 Threat，每个搜索线程的累加器与缓存约为 28 MiB。
12288 的棋子 FT 展开后最多占用约 1.8 GB，全宽 Threat 还会额外占用约 2.66 GB 的权重空间。
12288 的全宽 Threat 需要 64-bit 环境。

```sh
cargo run --release -p xtask -- build --edition layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 --profile production
cargo build --release -p tools --bin eval_sfens --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072
cargo clippy -p rshogi-core --all-targets --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 -- -D warnings
```

Cargo 的 edition feature 名称是在 preset 名称前加上 `edition-`。
若要直接指定组件，请启用与模型 FT 宽度匹配的 `layerstacks-dense-concat-<FT宽度>x16x64`，以及 `mode-specific`、`layerstack-arch`、与模型 FT 相符的 `ft-halfka_hm_merged` 或 `ft-halfka_merged`，并禁用默认 feature。
带 Threat 的模型需额外添加 `nnue-threat`，部分宽度模型还需添加对应的 `threat-width-*`。
直接指定组件适用于构建 rshogi-core。由于 tools 和 rshogi-usi 在各 crate 间的 feature 传递方式不同，请使用上述 edition feature 进行构建。
4096 / 6144 / 8192 / 12288 的内部维度 feature `layerstacks-<FT宽度>x15x64` 仅供 DenseConcat 使用。
`threat-width-3072` 仅供 6144、`threat-width-2816` 仅供 8192 的固定 DenseConcat edition 使用，且与其他部分宽度 feature 互斥。

对于文件头包含 `PSQT=` 的模型，请在与 FT 宽度和 Threat 宽度匹配的 edition 基础上添加 `nnue-psqt` 后进行构建（例如：`cargo build --release -p rshogi-usi --no-default-features
--features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none,rshogi-core/nnue-psqt`）。
EffectBucket 与 `prepacked-nnue` 的组合会在构建时被拒绝。

### FT 宽度 1024 / 1536 与 Threat 512

xtask preset 名称为 `layerstacks-dense-concat-<FT>-<FT宽度>x16x64-<后缀>`。请选择与模型的 FT 和 ThreatProfile ID 相匹配的后缀。

| 后缀 | ThreatProfile ID | Threat 维数 | `halfka_hm_merged` | `halfka_merged` |
|---|---|---|---|---|
| `threat512` | 0 | 216,720 | ✓ | — |
| `threat512_symdedup` | 4 | 216,720 | ✓ | — |
| `threat512_center_symdedup` | 5 | 216,720 | ✓ | — |
| `threat512_compact_symdedup` | 6 | 198,288 | ✓ | ✓ |
| `threat512_compact_direct` | 7 | 198,288 | ✓ | ✓ |

即使维数相同，ID 不同的模型之间也不能共用权重。ID 6 会根据玉的位置对 Threat 的格子做左右镜像，ID 7 则不镜像。

CPU 指令在构建时确定。请只执行与目标 CPU 相符的命令。同一 edition 的输出路径相同，如需保留两份，请先重命名首个输出文件。

```bash
ed=layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512_compact_direct
# AVX2
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo xtask build --edition "$ed" --profile production
# AVX-512 VNNI
RUSTFLAGS="-C target-cpu=x86-64-v4 -C target-feature=+avx512vnni" cargo xtask build --edition "$ed" --profile production
```

## xtask 的 WebAssembly target

可以指定 `--target wasm32-wasip1` 或 `--target wasm32-unknown-unknown`。
省略时将执行常规的原生构建。请提前通过 `rustup target add <target>` 添加所需的 target。

```sh
cargo xtask build --edition universal --target wasm32-wasip1 --profile dev
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --target wasm32-unknown-unknown
```

构建产物会从 `target/<target>/<profile>/rshogi-usi.wasm`（dev 为 debug）放置到 `engines/rshogi-usi-<edition>[+features]--<target>.wasm`。
若指定了 `CARGO_TARGET_DIR`，则位于该目录下。相对路径以 workspace root 为基准。
也可以在 manifest 的可选字段 `target` 以及 `list-binaries` 的 EDITION 列中查看 target。
原有的原生部署命名方式与旧版 manifest 的读取方式保持不变。

WASM 构建会拒绝非空的 `RUSTFLAGS`、`CARGO_ENCODED_RUSTFLAGS`、`CARGO_BUILD_RUSTFLAGS`。
为避免混入宿主机的 `target-cpu=native` 等设置，请取消设置（unset）这些环境变量，并将 WASM 专用配置移至 `CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS` 或 `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS`。
空的全局 flags 会从构建子进程中移除，target 专用 flags 则会原样传递给 Cargo。
该检查仅针对环境变量，不会检查用户 Cargo 配置中的 `build.rustflags` 等设置。
SIMD128 通过 target 专用 flags 中的 `-C target-feature=+simd128` / `-C target-feature=-simd128` 切换。
在支持 Relaxed SIMD 的环境中，若要使用针对 7 位输入的 NNUE 点积指令，
请在 target 专用 flags 中指定 `-C target-feature=+simd128,+relaxed-simd`。
不支持这些指令的环境无法加载包含它们的模块。若需兼容两类环境，
请将普通 SIMD128 版本另存为不同的文件，并在加载前检测是否支持 Relaxed SIMD。
即使 SIMD flags 不同，相同 edition、附加 features 与 target 的构建产物也会相互覆盖。
manifest 不会保存完整的 rustflags 记录。

`--features wasm-threads` 仅能在 WASM target 下指定。该选项用于启用 core 的多线程路径，并不提供 WASI 上的并行搜索或浏览器的线程池初始化。
同样不保证 `wasm32-unknown-unknown` 产物可直接集成到浏览器中，需在运行环境端另行完成集成。
在 WASI 中确认 `MaterialLevel=1` 下的启动情况时，可以使用 `scripts/run_wasi.mjs`。

## 固定 edition 的 WebAssembly 构建

在 WASI 中，可以通过 `node scripts/check_fixed_wasm.mjs` 验证 5 种 FT 的固定 `1536x15x32-none` edition 在 SIMD128 开启/关闭下的共 10 种配置。
该脚本会向 `cargo build -p rshogi-usi --target wasm32-wasip1 --no-default-features` 传入 edition feature 进行实际链接，并对每个构建产物执行 USI 启动冒烟测试。
此过程不经过 xtask。关于准备工作、单一 FT 的重新验证及 target 目录的说明，请参阅 [scripts 中的步骤](../scripts/README.md#fixed-edition-の-wasi-起動検証)。

该冒烟测试仅覆盖 Material 评估模式下的 `usi` / `isready` 阶段。
NNUE loader、forward 与搜索的正确性，以及面向浏览器的集成兼容性需要另行验证。

## 后续添加计划（本文档尚未涵盖的项目）

计划在单独的 Issue 中添加：

- `cargo xtask verify <binary>`：对现有二进制文件自动运行 USI 冒烟测试（usi/isready/readyok）进行验证。将在确定 preset → 推荐 NNUE 模型的映射策略后着手实现（Tier 2）。
- `cargo xtask clean --stale`：列出 / 删除旧的二进制文件（破坏性操作，附带用户确认提示）。
- preset → 模型对照表 / SPSA 调参后二进制文件的运维文档。

## 相关文档

- [`engines/README.md`](../engines/README.md)（二进制文件存放策略）
- [`docs/nnue-supported-architectures.md`](nnue-supported-architectures.zh-CN.md)（NNUE 架构一览）
- [`docs/nnue-architecture-detection.md`](nnue-architecture-detection.zh-CN.md)（自动检测逻辑）
