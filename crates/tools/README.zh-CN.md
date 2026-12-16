<!-- i18n-source: 04cb61f6d9e838387b2d328e3cc2c119b1af3497 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi tools

用于将棋引擎对局评估、训练数据生成与处理、性能测试及开局库维护的工具集。

| 用途 | 入口 |
|---|---|
| 将研究笔记附带记录的导出结果导入台账和待注册的树 | [book_mine master app-import](docs/book_mine.md#master-app-import-で研究ノートの読みを取り込む) |
| 根据台账中前两名着法的分差查找单侧单线区间（带遍历上限） | [book_mine master one-way](docs/book_mine.md#master-one-way-台帳から一本道の区間を探す) |
| 按到达权重顺序列出评估值接近树中 main 的候选着法，并输出指定双方候选着法的重新搜索队列。对于仅追踪了部分对手应手的局面，由未追踪的子节点继承剩余权重 | [book_mine master close-alternatives](docs/book_mine.md#master-close-alternatives-木の-main-に値が近い候補手を探す) |
| 指定内置 NNUE 的 `--fv-scale` 和分桶方式，重新评分或预处理训练数据 | [rescore_psv](docs/rescore_psv.md) / [preprocess_psv](docs/preprocess_psv.md) |
| 输出经 qsearch 后局面发生变化的训练数据行的 mask 与末端局面 | [preprocess_psv](docs/preprocess_psv.md) |
| 生成与处理训练数据 | [gensfen](docs/gensfen.md) / [数据处理工具选择指南](docs/pack_tools.md) |
| 续下已有棋谱完成一局对局 | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| 通过对局比较引擎实力 | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| 从 GUI 或脚本调用工具（通过 JSON 和文件处理参数定义、仅参数校验、进度与停止请求） | [从其他程序调用工具](docs/job-interface.md) |
| 验证搜索结果是否一致（使用 `--strict` 检查 nodes、score、PV、bestmove 以及未完成和缺失情况） | [compare_nodes](docs/compare_nodes.md) |
| 测试搜索速度与 DL 推理行数 | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| 测量 DL 策略与价值的一致率，检查与训练 PSV 的重复情况 | [dl_accuracy（ONNX Runtime 的指定与运行示例）](docs/dl_accuracy.md) |
| 使用 SPSA 调整搜索常量（支持将对局分配给多台机器上 worker 的 `--remote-worker`，以及核对 run-dir 副本的 `--verify-resume`） | [spsa](docs/spsa.md) / [操作手册](docs/spsa_runbook.md) |
| 以数量和少量 ID 样本汇总自我对局（先后手互换配对，使用 `--unpaired` 也支持单局）中离开开局库后的首个局面（出库局面）及未获胜方在中途占优的局面（`--chance-cp`），并生成树队列行及针对已有树缺失走法的更新行 | [book_mine tree seeds](docs/book_mine.md#tree-seeds-自己対局から次に読む根を作る) |
| 共享台账并行搜索多棵树（可通过 `--skip-gap` 对浅搜索分差明确的局面省略正式搜索；排除台账中浅搜索标记的条件与标签不一致的行；可通过 `--threads` 指定 worker 的搜索线程数；通过 `opts.extend` 从第 1 位着法起突破层数上限继续延伸，并最多以 FORCE 重新延伸 `opts.extend_rounds` 轮；通过 `opts.settle_rounds` 仅对传播后的线路追加搜索（开始 settle 后停止预先搜索）；沿用原始配置共享全部搜索条件，并可按树指定 `opts.multipv` / `opts.nodes` 与 `require_condition`；支持运行中向台账批量追加（带校验内存上限，统计并排除非法行与后续值冲突行，且已有的同值行也会继承预先搜索标记；通过 `--imported-journal` 可将导入的行写入与引擎搜索行不同的文件）；导出尚无搜索结果的请求局面（`--pending-secs`）；支持带计算量上限的可选预先搜索；通过 `--speculate-at` 在局面搜索中途按靠前着法提前搜索子节点；通过 `--speculate-priority` 将该预先搜索优先分配给高优先级树；附带停止统计） | [book_mine tree serve](docs/book_mine.md#常駐) |
| 导入其他台账的搜索结果（支持单次导入多个台账，通过 `--offsets` 从上次位置继续，通过 `--exclude-readings` 排除指定搜索记录） | [book_mine tree import-journal](docs/book_mine.md#別の台帳の読みの取り込み) |
| 在入队前仅依据台账构建树，统计可从台账构建的局面数与下一步需搜索的局面数（可通过 `--fingerprint` 按搜索机器的条件分别统计） | [book_mine tree estimate](docs/book_mine.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) |
| 检查多台机器的剩余任务量、截止前可搜索量以及未开始树的价值与重复情况，并输出未完成树的重新评分（`--rerank-table` / `--rerank-out`，将接收行中同一 `group` 的树统一为最小 priority，`--add` 新增的树也按同一标准评分并输出至 `<prefix>_rerank-add.jsonl`，必须提供各目标 own 对应的 walk 表，源数据按层最多顺序读取 16 次，更新行不可与 hold 或计划输出同时使用，通过 `--rerank-tiers` 套用包含 id、分类与当前 priority 分档的表格来决定 priority 与 group，存在改名迁移副本（同根、同 own）的树不解除 hold）、NOT_READY 续跑候选（`--not-ready-out` / `--not-ready-table`，使用 `--not-ready-sent` 排除刚发送的 id；若同时输出计划与续跑候选且两者出现相同 id，则在输出前报错）、以待发送行替换接收队列（含 NOT_READY 续跑）后按树统计的累计档位（`--band-per-tree`）、按 group 统计截止前完成预期的表格（`--group-table`），以及 hold 候选与迁移、新增、追加走法的计划（`<prefix>_plan.tsv` 与按机器拆分的 JSONL；能否放入目标机器按 priority 档位任务量判定，迁入目标受整机占比 `--move-max-ratio` 与档位完成时间 `--move-band-factor`（默认启用）限制；无进度记录的机器将已接收的树计为未开始；输出各档位完成时间 `<prefix>_bands.tsv`，并可通过 `--balance-priority`/`--balance-hours` 均衡紧急档位的负载偏斜）（发往源机器的走法追加会随树一并迁移；仅将权重确定的 own 终止局面标记为 reach-low） | [book_mine tree queue-review](docs/book_mine.md#tree-queue-review-台ごとの残りと未着手の木を点検する) |
| 借用外部开局库的树并以自身搜索结果赋值（仅存唯一着法的出库局面与确认点会连接到子节点继续搜索；main 按整个源数据重新传播后的值选定，nodes 也与合流后的最佳着法对齐；回到未完成局面的出库局面搜索结果也会暂缓注册） | [book_mine borrow](docs/book_mine.md#borrow-大きい定跡の木を借りる) |
| 将树的搜索结果与台账核对，附上包括合流在内的评估值来源并注册到源数据（支持在 serve 运行期间执行；混合多种搜索条件的树会按着法逐一记录 `cond`；通过 `--skip-keys <FILE>` 排除指定局面；通过 `--auto-skip-flip <OUT>` 对因翻转键合流而卡住的每棵树独立查找需排除的局面（并发数由 `--auto-skip-flip-jobs <N>` 指定，默认 4），对剩余问题（因多棵树组合而卡住的部分）从全部树的局面中并行缩减（仅在验证不通过时对树组合与局面执行 ddmin）并追加输出；通过 `--replace-curated` 同时替换 curated 局面的 main；即使分差达到或超过 `--alt-gap`，也可通过 `--bench-expanded` 将树中已继续展开的着法、通过 `--bench-single` 将直接搜索着法与无法确认后续的着法保留为 bench；可升变的角行、飞车、步兵的不升变着法会从 main/alt 降为 record 并从树的着法中剔除；可在 `--single-enqueue-out` 输出行中附加 `--walk-table` 的追踪权重、下限 `--single-min-weight` 及按权重档位设置的 priority `--single-priority-band`） | [book_mine tree register](docs/book_mine.md#定跡の元データへの登録) |
| 从根目录下收集已完成搜索的树输出目录，将已注册、未完成、id 前缀匹配、仅含第 0 层、包含被剔除搜索记录本身（key、nodes、sec 全部一致）的树，以及与已注册树或靠前候选内容相同的副本输出为带判定结果的表格，并将剩余项整理为传给 `tree register` 的列表 | [book_mine tree inventory](docs/book_mine.md#tree-inventory-登録していない読み終わった木の一覧) |
| 查看已完成树的延伸线与传播后最佳着法的差异，以及从实战着法出发的最佳走法序列 | [book_mine tree lines](docs/book_mine.md#tree-lines-延長線と実戦手の打ち切り理由) |
| 在分发任务前快速验证目标机器上 book_mine 的着法生成与局面更新能否正常运行（用于识别使用该 CPU 不支持的指令构建的程序） | [book_mine self-check](docs/book_mine.md#self-check) |
| 部署前统计因对局的开局库选项而不会使用开局库的局面，以及回到之前局面时仍可能被选中的开局库着法 | [book_option_check](docs/book_option_check.md) |
| 显示多个 serve 实例的进度、单 engine 与全部 worker 的 NPS、NOT_READY 结束数、各代深度、根据按先后手去重后的 DONE 实际记录推算的剩余量，以及预计到达 idle 的时间 | [book_mine tree status](docs/book_mine.md#tree-status-複数の台の進みと-idle-までの時間) |
| 校验开局库的 13 列源数据、搜索条件、值来源、schema 词表、合法着法，并确认 main 和 alt 中不包含可升变角行、飞车、步兵的不升变着法 | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| 向源数据追加或替换行（支持 curated 的全列替换，以及通过走法序列生成固定 main 的 `--line`） | [book_mine master add](docs/book_mine.md#master-add-元データへの行の追加と置換) |
| 按持续手数将序盘 main 的变更划分为 hold / replace，并优先保留指定键（`--continuation`、`--hold-keys`、`--deep-opp-freq`、`--deep-min-games`）。同时输出 hold 持续手数不足的分支中断局面列表（`--cuts-out`），以及以这些局面为根的树队列行（`--cuts-enqueue-out`，可通过 `--cuts-exclude-queue` 排除已有队列中的项） | [book_mine master hold-early](docs/book_mine.md#master-hold-early-序盤の-main-の替わりを保留に戻す) |
| 根据搜索日志中与首位评估值的平均分差生成追加/更新候选与报告（通过 `--alt-gap` 指定备选着法的分差；在有变动的已有行注释中追加记录） | [book_mine master add-reads](docs/book_mine.md#master-add-reads-読みから追加候補を作る) |
| 从源数据导出开局库、预设以及条件和搜索深度的注释（并行执行源数据局面校验与 tree 台账的解析验证，失败时恢复已有输出） | [book_mine master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) |
| 校验开局库源数据（局面校验的线程数可通过 `RAYON_NUM_THREADS` 指定） | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| 沿重点变化线合并源数据与 DONE 状态的树，生成带传播值的开局库供查看器使用 | [book_mine master line-db](docs/book_mine.md#master-line-db-注目の線を辿る定跡) |
| 从按去除手数后的 SFEN 排序的开局库中，追踪己方最佳着法及后续存在开局库着法的对手应手，将到达评估值不低于指定值的出库局面的线路导出为带变化的 UTF-8 KIF。如需包含对手未展开的应手，请指定 `--include-unexpanded-replies` | [book_mine master kif-tree](docs/book_mine.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す) |
| 将待导入研究笔记的开局库树去除合流与循环后，切分导出为附带候选着法、评估值、条件与来源信息的 JSON | [book_mine master slice](docs/book_mine.md#master-slice-で注目の線を-json-に書き出す) |
| 显示两个开局库在局面与着法上的差异 | [book_mine master diff](docs/book_mine.md#master-diff-2-つの定跡の差分) |
| 校验导出的开局库与预设 | [book_mine master check](docs/book_mine.md#master-check-書き出した定跡とプリセットの検査) |
| 支持通过 `--bridge-enqueue-out` 按权重顺序列出传播中断局面、去除与已有树的重复项并生成队列；支持替换 main，以及在保护旧 main 与 curated 的前提下，将较差的 alt 降级为 bench（备用），并将评估值大于 `--bad-eval` 且与基准分差小于 `--demote-line`（默认 100）的备用恢复（`--apply`、`--replace-curated`、`--demote-alts`、`--revive-bench`。降级与恢复使用 `--demote-line 100`，检查与 main 替换使用 `--line 40`。可通过 `--opp-records` 和 `--opp-bench` 分别将对手的 record 和 bench 纳入传播，且不向翻转局面连边。可升变的角行、飞车、步兵的不升变着法会从 main/alt 转为 record，且不从备用中恢复。可在 `--single-enqueue-out` 输出行中附加 `--walk-table` 追踪权重、下限 `--single-min-weight` 及按权重档位设置的 priority `--single-priority-band`） | [book_mine master audit](docs/book_mine.md#master-audit-定跡の元データの点検) |
| 假设己方走 main（指定 `--own-alts` 时也包含 alt）、对手按高水平对局频率或大型开局库着法行棋并进行追踪，输出己方开始搜索的局面与权重（使用 `--opp-records` 可附加高水平对局到达终止局面及其前 10、20 手时的局数、得分与胜负列） | [book_mine master walk](docs/book_mine.md#master-walk-自分が読み始める局面と重み) |
| 将自有 main 与外部开局库的最佳着法及指定分差以内的着法进行比对，列出开局库中断处、评估值来源、外部开局库后续以及高水平对局的局数与得分 | [book_mine master compare](docs/book_mine.md#master-compare-自前の定跡と外部定跡の突き合わせ) |
| 检查对局走法的缺口与已接收队列的覆盖情况，并按每局优先级输出用于衔接缺口的树以及为双方补全实战线路的树 | [book_mine master game-gaps](docs/book_mine.md#master-game-gaps-対局の手順と元データの抜け) |
| 核对落败对局中的崩盘点与传播后实战着法的评估值，输出用于衔接崩盘前缺口的树 | [book_mine master game-pave](docs/book_mine.md#master-game-pave-負けた局の崩れまでを定跡につなぐ) |
| 从初始局面或指定走法序列之后开始，交替追踪先手与后手的 main，输出中断局面与原因、own=bw 的树队列行以及带传播值的 KIF。循环判定也会计入指定走法序列中的局面 | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| 合并 walk 终止局面、传播中断处与返回开局库着法的表格，输出表格与 Markdown 报告，将出库局面分类为“有望”“需要封堵”“过浅”“评估值来源偏弱”，并将 good 以外的出库局面列入树计划（若延伸至源数据中无记录行的未决末端，则以该末端作为根节点；调整根节点时会同时核对出库局面与后续位置的已接收队列；所有章节中的局面编号均表示“第几手”= 该局面下一步要走的手数编号，先手行棋为奇数、后手行棋为偶数；表格包含局面行棋方 `turn` 与 `move_number` 列，若奇偶性不匹配则报错；走法核对与各出库局面的处理方式显示在 `path` 和 `enqueue` 列中；可通过 `--exclude-through` 将经过指定局面的出库局面从入队清单中排除） | [book_mine master exit-report](docs/book_mine.md#master-exit-report-版ごとの出口の報告) |
| 针对各候选战型，在轮到 RAMU 行棋的指定局面中改走指定着法替代 main 并进行追踪，输出表格与 Markdown 报告，用于比较出库局面评估值、置信度、高水平对局战绩、经过危险局面的权重以及分支后的对手着法（报告中的局面编号表示“第几手”= 该局面下一步要走的手数编号） | [book_mine master opening-report](docs/book_mine.md#master-opening-report-戦型の候補を比べる表) |
| 采用与 walk 相同的追踪方式，比较轮到 RAMU 行棋的局面中 main 的传播值与外部开局库的值，输出存在分歧的局面表格与 Markdown 报告，以及以开局库中断处为根的树队列行（附带已接收树的核对） | [book_mine master opp-book-diff](docs/book_mine.md#master-opp-book-diff-外部定跡と食い違う局面) |
| 追踪己方走 main、对手走 main/alt 可到达的出库局面，通过分层外部排序与已到达键归并进行分类，去除与已有树的重复项后生成队列 | [book_mine master exits](docs/book_mine.md#master-exits-元データを辿って出口を列挙する) |
| 缩小 Threat 宽度以生成速度测试用 net | [resize_nnue_threat](docs/resize_nnue_threat.md) |
| 重排 LayerStacks 的 FT 与 L1 列 | [permute_nnue_ft](docs/permute_nnue_ft.md) |
| 查找其他工具 | [按用途分类的全部工具一览](docs/tools-reference.md) |

关于 `tree serve` 启动时并行处理的线程上限与测量日志，请参阅 [常驻](docs/book_mine.md#常駐)。

`master audit --opp-joins` 会将直接到达源数据局面且目标局面评估值已知的对手合法着法纳入传播。详情请参阅 [audit 的对手合流着法](docs/book_mine.md#相手の合流手)。

`master audit --deep-plies N`（N 大于等于 1）在两个着法后续的源数据 main 均持续 N 手及以上时，也会将低于阈值的分差纳入处理范围。当不存在直接键时，会通过翻转键继续追踪。
`master audit` 与 `tree register` 的 `--switch-rule propagated` 不使用阈值：只要 main 与第 1 位着法的评估值均来自后续局面的传播结果，即便分差仅为 1 也会替换 main；若其中一方为直接搜索结果，则不予替换，并将延伸该着法的树队列行输出到 `--single-enqueue-out`（通过 `--exclude-queue` 排除已入队的树）。
`master cycles` 与 `master rejoin` 使用 `--direct-lookup` 时，会在假设对局仅以直接键查询开局库（不查询先后手翻转局面的条目）的前提下传播评估值，且不会在通过翻转键合流的局面处停止。未核查的局面数量将输出至标准错误，明细列表则输出至 `--direct-lookup-table <PATH>`。

`master audit` 与 `master rejoin` 在计算权重（`--opp-freq`）时，可通过 `--opp-book <PATH>` 针对局数不足的局面以及流向局数偏少着法的部分改按大型开局库的着法追踪（分配方式与 `master walk --opp-book` 相同）。
`master audit` 与 `master hold-early` 在通过 `--deep-opp-freq <PATH>` 传入频率开局库后，除对手的 main 外，还会追踪所有不少于 `--deep-min-games <N>`（默认 3）局的应手，并按最短持续手数进行判定。频率开局库在读取时会排除低于下限的着法。在 audit 中必须配合 `--deep-plies`，且显式指定 `--deep-min-games` 时必须提供频率开局库。

备用（bench）的恢复由 `tree register`（应用备用自身的 source 保护）和 `master audit --revive-bench` 执行，`borrow value` 不会将其恢复。导出时与 record 一样以 -30000 保留在 DB 中，并从预设中排除。

特征、着法标签以及共享 ONNX 推理 API 使用 [rshogi-dl](../rshogi-dl/README.zh-CN.md)。现有工具的 cp 输出保持不变。MCTS 的外部引擎连接请参阅 [rshogi-dl-usi](../rshogi-dl-usi/README.zh-CN.md)。

## 构建与运行

请在仓库根目录下执行。所需的 Rust 环境请参阅[构建步骤](../../docs/build.zh-CN.md)。
以下是在 Bash / Git Bash 中执行的示例。Windows 原生引擎的可执行文件需加上 `.exe` 后缀。

```bash
cargo build --release -p tools --bin shuffle_psv
cargo run --release -p tools --bin shuffle_psv -- --help
```

通常只需通过 `--bin` 选择所需的二进制文件。`kifu_player` 与 `dlshogi-onnx` 默认启用。
使用基本 plane / token 模型的 4 个工具请参阅[ONNX 模型输入](docs/onnx-models.md)。如需移除 TUI 与 ONNX 依赖，
请在构建参数中添加 `--no-default-features --features nnue-arch`。
`prepack_nnue` 还需要额外指定 `--features prepacked-nnue`。
默认的 `nnue-arch` 包含通用实现以及 1536x15x32、1536x15x64、2304x15x64 和 5 种 FT 的静态实现，
会以静态方式加载对应的无扩展 LayerStacks。PSQT、Threat、effect bucket、
指定 `ls_bucket=`、其他尺寸、prepacked 以及 architecture override 则使用通用实现。
其他尺寸也可以通过添加 `--features layerstacks-<尺寸>` 以静态方式加载。`<尺寸>` 中间的数字是
不含 shortcut 的数值。与实际尺寸的对应关系请参阅[NNUE 支持表](../../docs/nnue-supported-architectures.zh-CN.md#layerstacks)。
gensfen 与 rescore_psv 的 NativeBackend 会在加载日志中输出
`NNUE LayerStack implementation=static|dynamic`。
仅包含单一 NNUE 配置的快速构建（`rescore_psv`、`gensfen` 等直接调用 rshogi-core 的 NNUE 评估与搜索的工具）
请参阅[rescore_psv 的单配置构建](docs/rescore_psv.md#単一構成の-build)。
`rescore_psv` 的 `--dlshogi-onnx-model` 支持基本 plane 格式和 `stm-tokens-v1` 模型。
支持的 EP 及输入输出约定请参阅[rescore_psv](docs/rescore_psv.md#stm-tokens-v1-モデル)。
遇到外部 USI 返回 `info string Error:` 时会停止处理，不会保存无效的评估值。
`expand_psv_from_policy` 支持基本 plane 格式、`stm-tokens-v1` 以及扩展 plane 格式（AobaZero）的策略输入。
支持的 EP 及输入输出约定请参阅[expand_psv_from_policy](docs/expand_psv_from_policy.md)。
直接加载静态 LayerStacks 的诊断工具（`bench_nnue_eval` / `eval_sfens` / `nnue_saturation` /
`verify_nnue_accumulator`）需要 tools 的 `layerstack-arch` feature（已包含在 `nnue-arch` 中）。
请根据待诊断的模型指定对应尺寸。由于 feature 名称中间的数字不含 shortcut，
实际尺寸为 1024×16×64 的模型应使用 `layerstacks-1024x15x64`。
尺寸对应关系请参阅[NNUE 支持表](../../docs/nnue-supported-architectures.zh-CN.md#layerstacks)。

[`eval_sfens`](docs/eval_sfens.md)、[`nnue_saturation`](docs/nnue_saturation.md)、
[`bench_nnue_eval`](docs/bench_nnue_eval.md) 会在网络包含 `ls_bucket=` 时
自动选择对应的 routing。LayerStacks 最多支持 64 个 bucket（带 PSQT 时最多 32 个），`ls_bucket=` 最多支持 3 轴。
[`nnue_saturation`](docs/nnue_saturation.md) 使用网络的 QA（127 或 255）来判定 FT 因子的饱和情况。
`eval_sfens` 的 L1 诊断与 `bench_nnue_eval` 的 dense 部分测量会根据网络的 QA 和 Threat 设置生成 L1 输入。
`gensfen` 等原生工具也会自动选择文件头中的 spec。
各工具的选项设置请参阅[LayerStacks routing 支持表](docs/nnue-routing.md)。
核对 LayerStacks-DenseConcat 时，请使用与 FT 宽度和 Threat 宽度匹配的
[`eval_sfens` 专用 edition](docs/eval_sfens.md#layerstacks-denseconcat)。

## 快速开始

请将训练数据、NNUE 模型和进度系数放置在仓库外的共享根目录下，
并将其路径设置到环境变量 `SHOGI_DATA` 中。以下输入文件需提前准备好。
每次运行时为输出指定不同的名称，即可保留上一次的结果。

### 训练数据的生成与打乱

使用 [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) 可通过 NNUE 或 ONNX 模型的 MCTS 自我对局生成 HCPE3 训练数据。合法着法的先验概率除了均匀分布外，还可以根据子局面的 NNUE 评估值或静态搜索（quiescence search）的值生成（`--prior`）。根节点的候选着法统计信息可输出为 JSON Lines，并可根据强制搜索和先验概率提升来调整策略训练数据的访问次数。还可以为根节点的先验概率指定 Dirichlet 噪声。叶节点与根节点的 df-pn 可分别指定节点上限，两者均会采纳防守方存在分支的将死。LayerStacks 的 NNUE 可使用文件头中的 `ls_bucket` 设置。
指定 `--onnx` 时，可逐局使用 DL 模型的策略和价值进行生成。
可通过 [select_disagreement_starts](docs/select_disagreement_starts.md) 排除将死标签，在 DL 的评估范围内挑选分歧较大的起始局面，并通过 `--startpos-file` 指定。生成时还可指定认输阈值以及用于审计的继续对局。
可通过 [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) 从 HCPE3 生成带访问次数的 DL 训练行。使用 `--skip-invalid-games` 可排除包含非法着法等问题的对局，使用 `--value-eval-weight` 可混合胜负结果与局面评估。也可通过选项排除与重复局面判定相关的训练行、将死评估尾段的训练行，以及因达到最大手数而终局的对局。

可通过 [psv_to_dl_rows](docs/psv_to_dl_rows.md) 直接将已打乱的 PSV 作为 DL 训练行读取，并可选择添加 ONNX 策略和保存 HCPE3。可按需设置 GPU 显存上限。支持指定单标签和 dual-label，恢复运行时会 seek 到指定的行。
可通过 [psv_to_hcpe3_policy](docs/psv_to_hcpe3_policy.md) 为 PSV 添加 ONNX 模型的合法着法策略，生成用于 DL 训练的 HCPE3。可按 PSV 的 padding 或入玉分类切换模型。
[hcpe3_fit_eval_scale](docs/hcpe3_fit_eval_scale.md) 用于估计每个原始输入文件的评估值尺度。其输出的 `inverse_a` 可用于行转换的 `--value-eval-scale` 或重新标注的 `--eval-scale`。
[relabel_hcpe3](docs/relabel_hcpe3.md) 用于将 ONNX 模型的策略与获胜概率混合到 HCPE3 的访问分布和各着法评估值中。
使用 [hcpe3_duplicate_stats](docs/hcpe3_duplicate_stats.md) 的 `--conflict-rates` 可计算同系列内、同手数区间内的冲突率。默认情况下，可统计 HCPE3 训练行中同一局面的重复率及训练标签的不一致情况。

```bash
# 将 model.bin 替换为实际使用的评估函数。
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"
cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

`gensfen` 在结束时会显示局面数，并将 PSV 与结果 JSONL 保存到指定位置。
启用 `search-tree-sample` feature 时，还可以将搜索树中的局面采集到另一个 PSV 中。
采集的局面可在保留标记的前提下进行重新评估和展开。
[rescore_psv](docs/rescore_psv.md) 在使用 ONNX 对全部 PSV 进行追加恢复时会校验已有输出。对于基本 plane 格式，也支持加载仅含 value 的 ONNX 模型（不含 `output_policy`）。
[psv_entered](docs/psv_entered.md) 用于提取入玉行、创建 dual-label PSV、替换入玉的 base score，以及通过 `merge-score` 替换单标签的 score。
[expand_psv_from_policy](docs/expand_psv_from_policy.md) 也会将父节点的标记继承到展开后的局面中。
对于需要 LayerStacks 的 routing 或进度系数的模型，
请按照[启动时的配置条件](docs/nnue-routing.md#起動時の設定条件)进行指定。
`shuffle_psv` 的分块设置是为了避免将全部数据保存在内存中。内存、临时磁盘空间及
中断时的处理请参阅[shuffle_psv](docs/shuffle_psv.md)，生成过程中的 drain 与恢复请参阅
[gensfen](docs/gensfen.md)。训练本身通过外部训练器完成。
使用 [bullet-shogi](https://github.com/SH11235/bullet-shogi/tree/shogi-support) 时的训练步骤，请参阅其对应文档。

### 双引擎对局与统计

请准备好已完成评估函数等初始配置的 USI 引擎。
使用同一二进制文件对比模型的示例请参阅[tournament](docs/tournament.md)。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"
cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

`--games 10` 表示双方执先各 10 局，因此本例互换先后手后共 20 局。
使用起始局面集进行对比时，请添加 `--startpos-file`。
基于 NPS 的 Fischer 计时校正（`--nps-scaling`）与 Linux 的 NUMA 绑定（`--cpu-affinity numa`）
请参阅[tournament 的计时校正与 CPU 分配](docs/tournament.md#機械の速さによる時計の補正---nps-scaling)。
可通过 `--ponder 0:true 1:false` 为各引擎单独指定是否在对手回合预先搜索。
命中时会确认 PV 首步与 bestmove 一致后再采用评估值，严格的主 PV 则单独校验。
详情请参阅[ponder 设置与 CPU 分配](docs/tournament.md#相手手番の思考ponder)。
3 个及以上引擎对局时，每个 worker 默认最多常驻 2 个引擎。
如需修改，请使用 [`--max-live-engines-per-worker`](docs/tournament.md#エンジンの常駐数とメモリ)。
中断、动态调整局数及 SPRT 请参阅[tournament](docs/tournament.md)，
引擎启动时的内存页类型及不完整对局输入的处理请参阅[analyze_selfplay](docs/analyze_selfplay.md)。
`engine_init.jsonl` 也会记录启动或初始化失败的情况，未能创建进程时 PID 为 `null`。
`tournament` 会将在对局中或 `new_game` 期间收到的 `info string Error:` 视为对局错误并进行重试。
若在启动或初始化阶段收到该信息，则会停止整场赛事。
在正常对局 worker 结束时，若检测到引擎异常退出，或超过退出等待时限后被强制终止，该次 run 将被判定为无效。

### 搜索运行验证

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

使用子力评估进行短时搜索，在控制台输出 NPS，并在 `benchmark_results/` 中保存 JSON。
使用 NNUE 进行性能对比时，请明确指定 `--nnue-file` 及所需的 routing，
并统一 [benchmark](docs/benchmark.md) 或 [search_only_ab](docs/search_only_ab.md) 的条件进行测试。

## 通用注意事项与相关资料

- 各 CLI 的全部选项可通过 `cargo run --release -p tools --bin <名称> -- --help` 查看。
- 通用的输入文件收集逻辑不会静默忽略无法读取的目录，而是会返回错误。
- 输入输出的保护、覆盖与恢复约定因工具而异。请查看各文档中关于输出的说明。
- [prep_hcpe](docs/prep_hcpe.md) 会根据内存预算切换 shuffle 方式，并在开始时显示使用量估算。
- [HCPE 的 38 byte 格式与 padding](docs/hcpe-format.md)、[LayerStacks routing 与进度系数](docs/nnue-routing.md)。
- CSA client 的日志按单局统计。结果未定的对局会从胜负统计和训练数据提取中排除，也不纳入 SPRT 统计。
  详情请参阅[分析](docs/analyze_selfplay.md)与[KIF 转换](docs/jsonl_to_kif.md)。
- [jsonl_to_kif](docs/jsonl_to_kif.md) 会使用 meta 中的对局者标签，输出反映先后手互换的 KIF。
- Floodgate 的 HTTPS 获取使用 OS 的证书存储。精简 Linux 容器中请预先准备好 `ca-certificates`。
  加密 provider 为 `ring`，构建时需要 C 编译器（无需 CMake / NASM）。
- [命令示例集](examples/README.md)、[训练数据追加流水线](docs/training_data_pipeline.md)。
- CSA 连接客户端位于独立的 crate 中。请参阅[csa_client 的使用步骤](../rshogi-csa-client/examples/README.md)。

`master rejoin` 可通过 `--opp-records --opp-bench --bridge-replies` 使用与检查相同的对手着法与传播逻辑。`master exit-report` 的断点仅针对 walk 中 RAMU 一方与局面行棋方一致的组合判定权重和目标。能够到达目标的树上离开开局库后的首个局面，会沿源数据的单线路径追踪，并划分为有望与未决两类。指定 `--own-alts` 时，会连同 walk 终止处的局面一起报告己方的替代着法，并将满足以下条件的根节点加入队列：走棋后紧接着存在对手的合法着法，且在未被排除的路径上存在未决的 alt。

源数据间的 main 变更、到达走法序列和应手持续率请参阅[book_mine master main-changes](docs/book_mine.md#master-main-changes-元データの-main-の変更)，固定台账范围请参阅[master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) 的 `--journal-limit`。
