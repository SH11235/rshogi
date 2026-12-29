<!-- i18n-source: a2a2e966dec9699aa82e60f002a2c78cb0c3d71e -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi tools

用于将棋引擎对局评估、训练数据生成与处理、性能测试及开局库维护的命令行工具集。

## 按用途查找

| 想做的事 | 入口 |
|---|---|
| 通过对局比较引擎实力 | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| 续下已有棋谱完成 1 局对局 | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| 使用 SPSA 调整搜索常数 | [spsa](docs/spsa.md) / [运维手册](docs/spsa_runbook.md) |
| 通过对局一次性测量多个功能开关与系数的效果 | [spsa 的测量](docs/spsa.md#摂動だけを掛けて主効果を測る) / [spsa_main_effects](docs/spsa_main_effects.md) |
| 生成训练数据 | [gensfen](docs/gensfen.md) / [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| 加工、预处理或重新评估训练数据 | [数据处理工具选择指南](docs/pack_tools.md) / [preprocess_psv](docs/preprocess_psv.md) / [rescore_psv](docs/rescore_psv.md) |
| 将 NNUE 的评估值与原训练数据的评估值混合后用于蒸馏 | [psv_dual_label distill-scores](docs/psv_dual_label.md#nnue-の静的評価から蒸留用の-sidecar-を作る) |
| 制作 DL 训练用数据 | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| 测量搜索速度，比较两个引擎在搜索阶段的性能 | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| 比较深度学习引擎的推理统计数据 | [search_only_ab](docs/search_only_ab.md#dl-エンジンを訪問数で比べる) |
| 验证搜索结果是否一致 | [compare_nodes](docs/compare_nodes.md) |
| 测量诘将棋的解题时间，检查作品的余诘、非限定与变同 | [mate_bench](docs/mate_bench.md) |
| 检查 DL 策略/价值一致率及与训练数据的重叠 | [dl_accuracy](docs/dl_accuracy.md) |
| 诊断或转换 NNUE 模型 | [eval_sfens](docs/eval_sfens.md) / [resize_nnue_threat](docs/resize_nnue_threat.md) / [permute_nnue_ft](docs/permute_nnue_ft.md) |
| 保留原始分值并反复编辑开局库 | [book_merge](docs/book_merge.md) |
| 搜索开局库树并写入源数据 | [book_mine tree](docs/book_mine.md#tree-台帳を共有する独立した木) |
| 减少多台机器对同一局面的同时搜索 | [book_mine tree serve](docs/book_mine.md#複数台での局面予約) |
| 输出搜索中的树快照与接下来要搜索的局面（可通过 `--memo-dir` 复用判定结果） | [book_mine tree estimate --snapshot-root](docs/book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) |
| 检查与导出开局库源数据（写入与添加时会检查手数的奇偶与行棋方是否一致） | [book_mine](docs/book_mine.md#元データの管理) |
| 将他人的对局与开局库的 main 路线对照，根据各出口的胜、和、负，查找胜负与开局库的值相矛盾的出口和对局、对手的开局库延续得更远的浅出口，以及出口局面评估值较好的对局 | [book_mine master game-exits](docs/book_mine.md#master-game-exits-他者の対局を-main-の線に当てた出口) |
| 沿开局库的主线前进，查找打破循环的着法 | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| 对局前检查开局库选项 | [book_option_check](docs/book_option_check.md) |
| 从 GUI 或脚本调用工具 | [从其他程序调用工具](docs/job-interface.md) |
| 查找其他工具 | [按用途分类的全部工具列表](docs/tools-reference.md) |

## 构建与运行

请在仓库根目录下执行。所需的 Rust 环境请参阅[构建步骤](../../docs/build.zh-CN.md)。以下示例适用于 Bash / Git Bash；Windows 下的可执行文件带有 `.exe` 后缀。

```bash
cargo build --release -p tools --bin benchmark
cargo run --release -p tools --bin benchmark -- --help
```

通常只需用 `--bin` 指定要使用的工具。省略 `--bin` 时，会一并构建当前已启用 feature 所涵盖的二进制文件。

### 按需选择 feature 与附加设置

默认启用 `nnue-arch`、`dlshogi-onnx` 和 `kifu-player`。`kifu-player` 用于构建棋谱查看器 `kifu_player` 并启用 CSA 回放功能（`csa-replay`）。仅在需要调整构建配置时参考下表。

| 目的 | 设置与参考 |
|---|---|
| 去掉 TUI、ONNX 和 CSA 回放依赖进行构建 | `--no-default-features --features nnue-arch`（不包含 `kifu_player`、`ek_testset`、`nyugyoku_metrics` 及 ONNX 相关工具） |
| 构建 `prepack_nnue` | `--features prepacked-nnue` |
| 采集搜索树内的局面及其静态评估值 | `--features search-tree-sample`，详见 [gensfen](docs/gensfen.md) |
| 针对单一 NNUE 结构高速构建 | [单一结构构建](docs/rescore_psv.md#単一構成の-build) |
| 在诊断工具中读取非默认尺寸的 LayerStacks | `--features layerstacks-<尺寸>`，尺寸对应关系请参阅[NNUE 支持表](../../docs/nnue-supported-architectures.zh-CN.md#layerstacks) |
| 指定 LayerStacks 路由方式与进度系数 | [LayerStacks routing 对应表](docs/nnue-routing.md) |
| 确认 ONNX 模型输入格式与支持的工具 | [ONNX 模型输入](docs/onnx-models.md) |

## 快速开始

### 确认搜索运行正常

无需外部模型，使用子力评估执行一次短搜索。控制台会输出 NPS，结果 JSON 保存在 `benchmark_results/` 中。

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

使用 NNUE 进行性能对比时，请显式指定 `--nnue-file` 与所需的 routing 设置。统一测试条件的方法请参阅 [benchmark](docs/benchmark.md) 或 [search_only_ab](docs/search_only_ab.md)。

### 两个引擎的对局与统计

准备两个已配置好评估函数等初始设置的 USI 引擎并运行。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"

cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

- `--games 10` 表示每个方向 10 局，交换先后手共 20 局。重新运行时请指定新的输出目录。
- 比较棋力时，请准备每行一个局面的开局局面文件并通过 `--startpos-file` 指定。省略时所有对局都会从初始局面开始。
- 使用同一二进制文件对比不同评估函数的示例、SPRT、中断与错误处理请参阅 [tournament](docs/tournament.md)。
- 根据对局条件，另请参阅[基于 NPS 的计时校正](docs/tournament.md#機械の速さによる時計の補正---nps-scaling)、[ponder 与 CPU 分配](docs/tournament.md#相手手番の思考ponder)、[引擎常驻数量与内存](docs/tournament.md#エンジンの常駐数とメモリ)。
- 不完整对局日志的处理以及引擎启动时内存页类型的查看方法请参阅 [analyze_selfplay](docs/analyze_selfplay.md)。

### 生成与打乱训练数据

请将训练数据、NNUE 模型和进度系数存放在仓库外的共享目录中，并将该目录路径设置为环境变量 `SHOGI_DATA`。以下示例需提前准备好 `$SHOGI_DATA/nnue/model.bin`。

```bash
: "${SHOGI_DATA:?请设置 SHOGI_DATA}"
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"

cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

- `gensfen` 会在输出目录保存 `gensfen.psv` 与结果 JSONL。`shuffle_psv` 按分块大小处理以控制内存占用。
- 中断与续跑条件请参阅 [gensfen](docs/gensfen.md) 与 [shuffle_psv](docs/shuffle_psv.md)。
- 需要进度系数等设置的 LayerStacks 模型请按[启动时的配置条件](docs/nnue-routing.md#起動時の設定条件)指定。
- 训练本身由外部训练器完成。NNUE 训练请参阅 [tatara](https://github.com/SH11235/tatara)。

其他训练数据处理流程请参阅以下文档：

| 目的 | 参考 |
|---|---|
| 通过 MCTS 自对弈生成 HCPE3 训练数据 | [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| 重新评估 PSV 中的局面（支持 TensorRT 的 CUDA Graph） | [rescore_psv](docs/rescore_psv.md) |
| 提取入玉局面并替换评估值 | [psv_entered](docs/psv_entered.md) |
| 将 PSV 或 HCPE3 转换为 DL 训练样本 | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| 将 ONNX 模型的预测融入 HCPE3 的策略和评估值，保留将死评分（绝对值大于或等于 30,000） | [relabel_hcpe3](docs/relabel_hcpe3.md) |
| 查看训练数据追加流程 | [训练数据追加流水线](docs/training_data_pipeline.md) |

## 通用注意事项

- 命令行工具的选项可通过 `cargo run --release -p tools --bin <名称> -- --help` 查看。需要额外 feature 的工具请附带与构建时相同的 `--features`。
- 通用输入文件收集不会静默跳过无法读取的目录，而是直接返回错误。
- 输出保护、覆盖与续跑规则因工具而异，请查看各工具的文档。
- Floodgate 的 HTTPS 获取使用操作系统证书库；精简 Linux 容器中请安装 `ca-certificates`。加密实现使用 `ring`，构建需要 C 编译器，但不需要 CMake 和 NASM。

## 相关资料

- [按用途分类的全部工具列表](docs/tools-reference.md) / [命令示例集](examples/README.md)
- [HCPE 38 字节格式与填充](docs/hcpe-format.md) / [LayerStacks routing 与进度系数](docs/nnue-routing.md) / [ONNX 模型输入](docs/onnx-models.md)
- [CSA 连接客户端步骤](../rshogi-csa-client/examples/README.md)
- CSA 日志分析与 KIF 转换：[analyze_selfplay](docs/analyze_selfplay.md) / [jsonl_to_kif](docs/jsonl_to_kif.md)
- Policy/value 模型推理与搜索 crate：[rshogi-dl](../rshogi-dl/README.zh-CN.md) / [rshogi-dl-usi](../rshogi-dl-usi/README.zh-CN.md)
