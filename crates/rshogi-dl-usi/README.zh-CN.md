<!-- i18n-source: e2b02b73c932c22b1900dfbda75346db1e659338 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-dl-usi

这是一款使用 policy/value 模型的 MCTS USI 引擎。运行时需要基本格式（basic）、`stm-tokens-v1` 格式或 `stm-tokens-v2-*` 格式的 ONNX 模型，以及支持 ONNX Runtime API 24 的共享库。本引擎不附带模型。

```bash
cargo build --release -p rshogi-dl-usi --features onnx
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/rshogi-dl-usi
```

用于对比测试的 feature `--features onnx,policy-validation-reduction` 可将 policy 输出的有限性检查切换为非短路遍历。该项默认禁用，对 NaN 和无穷大的拒绝条件不变。

如需使用 pinned host memory 接收 CUDA 推理结果，请指定 `--features onnx,cuda-pinned-output`。默认禁用。

如需在基本 plane 输入的 CUDA 推理中使用单局面专用会话，请指定 `--features onnx,cuda-basic-single-row-session`。当 `DNN_Batch_Size` 设为 2 及以上时，初始化时会再次加载模型，影响启动时间和内存占用。

global allocator 默认为 [mimalloc](https://github.com/microsoft/mimalloc)。由于 `libmimalloc-sys` 需要编译 C 源码，因此需要 C 编译器。如需与系统分配器进行对比，请使用 `--no-default-features --features onnx` 构建。

在 Windows 上，请将共享库替换为 `onnxruntime.dll`，并使用扩展名为 `.exe` 的可执行文件。所需的 CUDA / cuDNN 等依赖库也请按照 runtime 的要求进行部署。

启动后的配置示例如下。

```text
usi
setoption name DNN_Model value /path/to/model.onnx
setoption name Device value 0
isready
position startpos moves 7g7f
go nodes 128
```

`DNN_Model` 用于指定满足以下规格的模型：input1 为 62 通道，input2 为 57 通道，policy 为 2187 个 logits，value 为经 sigmoid 处理后的行棋方期望得分。若遇到不支持的 shape 或非有限值输出，则会报错。

| 选项 | 默认值 | 含义 |
|---|---|---|
| DNN_Model | model.onnx | ONNX 模型路径。相对路径以进程工作目录为基准 |
| Device | 0 | CUDA device id。-1 表示 CPU。在 `GpuProvider=DirectML` 下表示 DXGI 适配器编号 |
| CudaTF32 | true | 设为 false 以禁用 CUDA TF32；设为 true 则保持 runtime 的默认设置。在 CPU 上无效 |
| TensorRT | false | 使用 NVIDIA TensorRT 的 FP16 运行模型（同时支持 token 输入和基本格式输入） |
| TensorRTGraph | false | 在基本格式（float / u8）和 token 格式下，使用 CUDA Graph 运行满额批次。适用于 Linux 和 Windows 的 CUDA 12 |
| TensorRTCacheDir | 空 | TensorRT 引擎的缓存目录 |
| NNCacheMiB | 0 | raw policy/value 缓存上限（MiB）。0 表示禁用，最大 1024 |
| DNN_Batch_Size | 1 | 单次推理合并的叶节点数上限。当 `DiscardPendingLeafCollisions=true` 时表示收集尝试次数的上限。范围 1~256，1 表示标量搜索 |
| MaxBatchRows | 0 | 每次推理的实际输入行数上限，含预读，不含补齐行。0 表示禁用。启用时要求 `DNN_Batch_Size ≥ 2`, `PrefetchRows < MaxBatchRows ≤ DNN_Batch_Size` |
| InferenceSlots | 1 | 推理槽位数。范围 1~8。设为 2 及以上时并行执行叶节点收集与多批次推理 |
| TreeMemoryMB | 0 | 搜索树内存上限（MiB，范围 0~65536）。共享搜索中 0 表示自动，串行搜索中 0 表示 4096 MiB |
| C_init | 150 | PUCT 初始系数的百分比（150 表示 1.5）。范围 1~10000 |
| Softmax_Temperature | 100 | 合法着法 softmax 温度的百分比（100 表示 1.0）。范围 1~10000 |
| MaxMovesToDraw | 512 | 包含起始局面手数在内的和棋手数上限。范围 0~100000 手，0 视为 100000 手 |
| MoveOverhead | 50 | 从计时器中扣除的时间余量（ms） |
| EnteringKingRule | CSARule27 | 现有 core 的入玉宣言规则 |
| FpuMode | Fixed | 未访问着法的价值计算方式：Fixed（固定 0.5）、Cumulative（每次选择累加）、Visited（已访问边之和） |
| OutgoingVisitStats | false | 将节点自身评估排除在父节点统计之外，并在 FPU、Q 平均值及 PUCT 访问次数中计入虚拟访问 |
| FpuReductionMilli | 270 | 内部节点 FPU 降低系数的千倍值 |
| RootFpuReductionMilli | 0 | 根节点 FPU 降低系数的千倍值 |
| CpuctLogFactorMilli | 0 | 对数项系数的千倍值。0 表示禁用 |
| C_base | 28288 | 对数项的基准访问次数。范围 1~1000000。当 CpuctLogFactorMilli 为 0 时不生效 |
| CpuctLogAddOne | false | 在对数项的访问次数上加 1 |
| RootHasOwnCpuct | false | 在根节点使用专用的初始系数与对数项 |
| C_init_root | 150 | 根节点专用 PUCT 初始系数的百分比。范围 1~10000。仅在 RootHasOwnCpuct 为 true 时生效 |
| RootCpuctLogFactorMilli | 0 | 根节点专用对数系数的千倍值 |
| C_base_root | 28288 | 根节点专用基准访问次数。范围 1~1000000。仅在 RootHasOwnCpuct 为 true 且 RootCpuctLogFactorMilli 非 0 时生效 |
| RootCpuctLogAddOne | false | 在根节点专用对数项的访问次数上加 1 |
| CpuctStdevScaleMilli | 0 | 按标准差校正搜索系数的缩放比例（千倍值）。0 表示禁用 |
| CpuctStdevPriorMilli | 200 | 胜率尺度下标准差先验值的千倍值 |
| CpuctStdevPriorWeightMilli | 2000 | 方差先验值权重的千倍值 |
| StagedExpansion | false | 按与先验概率成比例的时机，逐个将子节点加入选择候选。不能与 `FpuMode=Visited`、根节点的 Dirichlet 噪声、强制访问、先验概率提升同时使用 |
| RootExpansionTemperature | 100 | 按根节点胜率改变根节点先验概率指数的温度的百倍值。100 表示禁用 |
| UCT_Threads | 1 | 搜索同一棵树的工作线程数。范围 1~8 |
| WorkerBatches | 2 | 共享树模式下每个工作线程持有的批次数。范围 1~2。不影响 `UCT_Threads=1` 的串行搜索 |
| Eval_Coef | 600 | 用于乘以所显示胜率对数几率的系数。范围 1~10000 |
| ScoreFromBestMove | false | 设为 true 时，以根节点行棋方视角显示最佳着法的胜率。若最佳着法未访问或本选项为 false，则使用根节点的胜率 |
| PV_Interval | 0 | 搜索过程中输出主要变例的最短间隔（ms）。0 表示仅在结束时输出；设为正值时，在每次 simulation 或推理批次完成时检查间隔 |
| MultiPV | 1 | 范围 1~600。设为 2 及以上时，在搜索过程中及结束时显示排名靠前的候选着法的主要变例。排序时确定胜优先，确定负排在最后，同级则依次按访问次数、先验概率排序。每行的 nodes 为对应候选着法的已完成访问次数，nps 为整体搜索速度。每行的 score 由对应候选着法的胜率换算而来，第 1 行无论 ScoreFromBestMove 如何设置均采用最佳着法的值；若未访问则省略 score。若根节点可宣言胜，则仅输出 1 行常规主要变例 |
| DebugMessage | false | 设为 true 时，在搜索结束时输出根节点所有候选着法的访问次数、先验概率及根节点行棋方视角下的胜率 q；未访问着法显示为 q none。行棋开始阶段的耗时输出在 `turn_start` 中 |
| Resign_Threshold | 0 | 认输阈值（千分比，范围 0~1000）。最佳着法胜率低于阈值时认输；0 表示禁用。未访问时不依据胜率认输 |
| UCT_NodeLimit | 10000000 | 包含继承部分在内的根节点已完成访问次数上限（最大 1000000000）。显式设为 0 表示禁用 |
| LoadModelOptions | false | 设为 true 时，在初始化和 isready 时读取模型同目录下的配置文件 |
| DrawValueMode | Fixed | 和棋的价值模式：Fixed 恒为 0.5，Mover 依据上一步走棋方选择设定值，Root 依据根节点行棋方选择设定值。Mover 模式下不将和棋作为确定结果向上传播至父节点 |
| Draw_Value_Black / Draw_Value_White | 各 500 | Mover 模式下的先手/后手价值（0~1000）。走棋方取设定值，对手取其补数。根节点本身为和棋时按根节点行棋方的值报告 |
| DrawValueBlack / DrawValueWhite | 各 500 | Root 模式下的先手/后手价值（0~1000）。根节点行棋方取设定值，对手取其补数 |
| HandRepetitionMode | Disabled | 在非根节点上，比较包含根节点之前对局历史在内的最近 16 手中相同棋盘局面的持驹。LeafValue 将持驹占优判为胜、劣势判为负来评估叶节点；Proven 还会将该胜负作为确定结果向上传播至父节点 |
| TwofoldRepetition | false | 在包含根节点在内的搜索中，若最近 16 手内再次出现相同局面则判为和棋，若为连续将军则判将军方负。根节点之前的历史沿用常规四次重复判定 |
| HistoryWindowRepetition | false | 将新建非根叶节点的重复判定切换为检查前 4~16 手相同局面或持驹优劣的方式。启用后不再使用常规四次相同局面判定、TwofoldRepetition 和 HandRepetitionMode |
| GenerateAllLegalMoves | true | 设为 false 时，省略步兵、角行、飞车可升变着法的不升变，以及香车进入敌阵第 2 段时的不升变。`position` 命令中的着法序列仍接受全部合法着法 |
| Random_Ply | 0 | 执行随机抽取的截止手数。0 表示禁用。优先采用根节点的确定结果与确定胜着法。抽取时排除确定负的着法，依次按访问次数、先验概率排序，截取至首个未访问着法或超出容许差值的着法之前，按与访问次数的逆温度次幂成正比的概率随机抽取。使用操作系统提供的随机数，无法通过指定 seed 复现 |
| Random_Temperature | 10000 | 用于访问次数权重的温度（千分比） |
| Random_Temperature_Drop | 1000 | 每 2 手的温度衰减量（千分比，温度下限为 0.1） |
| Random_Cutoff | 15 | 相对首位着法容许的胜率差（千分比） |
| Random_Cutoff_Drop | 0 | 每 2 手容许差值的衰减量（千分比，容许差值下限为 0） |
| PropagateOutcomeBounds | false | 将子节点的胜负上下界反转后向上传播至父节点，上下界重合时确定该局面。在 Mover 模式下不确定内部节点的和棋 |
| CorrectProvenValues | false | 在结果已确定的节点及其祖先节点上，将历史访问的价值校正为确定值 |
| PreferMateDistance | false | 确定胜着法优先选择较短手数，确定负着法优先选择较长手数 |
| BestMoveMode | LowerConfidenceBound | 按确定胜、和棋/未确定、确定负的顺序优先选择。Visits 在结果及有效将死手数条件相同时选择访问次数最多的着法。VisitGatedQ 在根节点结果未确定且基准着法为中间档的已访问着法时，在同档内对超过所需访问次数的候选着法比较 Q 值。LowerConfidenceBound 在同样情况下，对访问次数不低于访问最多着法一定比例的候选着法比较胜率的下置信界。两者均不可与 VisitLeadEarlyStop 同时使用，但可与加时及基于访问分布的提前结束同时使用，这些时间判定仍以访问次数第一的着法为基准。在开局随机抽取生效的手数范围内优先使用随机抽取 |
| BestQExponent | 40 | `VisitGatedQ` 常规情况下所需访问比例的指数 |
| BestQFloorMilli | 180 | `VisitGatedQ` 常规情况下所需访问比例的下限（千分比） |
| BestQStrictExponent | 25 | `VisitGatedQ` 少量访问时所需访问比例的指数 |
| BestQStrictFloorMilli | 325 | `VisitGatedQ` 少量访问时所需访问比例的下限（千分比） |
| BestQStrictBelowVisits | 100 | `VisitGatedQ` 中，若根节点访问次数低于此值则采用少量访问条件 |
| BestLcbSpread | Fixed | `LowerConfidenceBound` 的标准误差取法。Fixed 使用胜率尺度下 0.25 的固定标准差，Measured 使用由子节点价值平方和求出的标准误差 |
| BestLcbStdevsMilli | 1960 | `LowerConfidenceBound` 中从平均值减去的标准误差倍数（千分比） |
| BestLcbMinVisitsMilli | 150 | `LowerConfidenceBound` 中参与比较的候选着法所需的、相对访问最多着法的访问次数比例（千分比）。恰好等于该比例的候选着法也包括在内 |
| BestLcbInPV | false | 使用 `LowerConfidenceBound` 时，主要变例的第 2 手及以后也按同一规则选取 |
| VirtualLoss | false | 设为 true 时，将批次中等待评估的访问临时按胜率 0 计入边的平均值，并据此在搜索中选择着法 |
| DiscardPendingLeafCollisions | false | 丢弃碰撞到等待推理叶节点的尝试，并将虚拟访问保留至批次结束。此时将 `DNN_Batch_Size` 作为尝试次数的上限 |
| GpuProvider | CUDA | `Device` 大于等于 0 时的执行提供程序。可选 CUDA 或 DirectML（仅限 Windows） |
| TensorRTCachePerConfiguration | false | 设为 true 时，按模型内容、GPU 名称、`DNN_Batch_Size`、输入格式、精度及 ONNX Runtime 构建信息将缓存分目录存放。需要指定 `TensorRTCacheDir` 并具备 CUDA 12 runtime |
| TensorRTTimingCache | false | 设为 true 时，将 TensorRT builder 测得的各层运行时间保存在 `TensorRTCacheDir` 根目录下，供其他模型或不同 `DNN_Batch_Size` 构建引擎时复用。需要指定 `TensorRTCacheDir` |
| TensorRTContextMemorySharing | false | 设为 true 时，在各 TensorRT 执行上下文之间共享工作区 device 内存 |
| TensorRTLayerNormFP32 | false | 设为 true 时，在 TensorRT 的 FP16 引擎中以 FP32 执行 LayerNorm 内的 Pow 和 Reduce。引擎将在名称包含 `layer-norm-fp32` 的子目录中重新构建 |
| TensorRTBatchProfiles | `<empty>` | 基本格式 TensorRT 模型使用的附加批次上限，例如 `16,32,48,64`。需以升序指定大于等于 1 且小于 `DNN_Batch_Size` 的不重复整数，`DNN_Batch_Size` 会自动追加至末尾。留空表示使用单个 profile。不可与 token 格式或 `TensorRTGraph` 同时使用，否则报错 |
| InferenceThreads | 1 | ONNX Runtime 在单个算子内部使用的线程数。范围 1~256，用于在 `Device=-1` 时多核执行 CPU 推理 |
| NNCacheStorage | FullPolicy | 每条缓存保存的 policy 内容。FullPolicy 保存全部 2187 项，LegalMoves 仅保存合法着法对应的 policy 项 |
| NNCacheWays | 1 | 一个局面可放入的缓存槽位数（1~16）。1 表示由 hash 决定唯一位置，冲突时覆盖。2 及以上时可放入连续槽位组中的任一位置。槽位已满时，FullPolicy 替换最久未使用的槽位，LegalMoves 替换最早写入的条目所在的槽位（条目本身仍按写入顺序从最旧的开始被覆盖）。FullPolicy 因每个槽位需记录使用时刻，同样 NNCacheMiB 下的条目数略有减少 |
| NNMinBatchSize | 1 | 最小执行批次宽度（1~DNN_Batch_Size）。不足的行通过复制同一局面补齐，但仅采用真实局面的输出 |
| TensorRTPadToGraph | false | 启用 TensorRTGraph 时，将不满额的批次也补齐至 DNN_Batch_Size 行并通过 CUDA Graph 执行，丢弃补齐行的输出 |
| MoveHorizonTime | false | 根据手数和 MaxMovesToDraw 计算最小、最佳和最大思考时间。false 时采用固定公式：剩余时间的 1/30 加上加秒和读秒 |
| NetworkDelay | 400 | 按手数分配时间公式中的通信余量（ms） |
| NetworkDelay2 | 1400 | 同一公式中为防止包干制（无读秒、无加秒）超时而从基本用时中扣除的余量（ms） |
| MinimumThinkingTime | 2000 | 同一公式中的最小思考时间（ms）。剩余时间优先 |
| SlowMover | 100 | 同一公式中最佳时间的倍率（%） |
| RoundUpToFullSecond | true | 在同一公式中将思考时间向上取整至整秒 |
| VisitLeadEarlyStop | false | 在经过常规预算的 1/10 且达到最小时间后，若首位着法与比较对象着法（通常为次位）的访问次数之差大于预估剩余访问次数，则提前结束搜索。若合法着法唯一，则在达到最小时间时结束。仅在 BestMoveMode=Visits 时可用 |
| ExtendCloseSearch | false | 从第 21 手起，若剩余基本用时超过判定时常规预算的 2 倍，且前 2 名候选着法访问次数接近或次席胜率更高，则仅延长一次，最多延长至 2 倍 |
| VisitDistributionInterval | 100 | 根节点每累计完成多少次访问后比较一次访问分布 |
| MinVisitKLGainMicros | 0 | 若相比上次的访问分布 KL 增量按单次访问平均后低于设定值的百万分之一，则在达到最小时间后停止。0 表示禁用 |
| PolicyKLTime | false | 将访问分布相对于策略的 KL 值的 4 倍（裁剪至 0.5~4 倍）乘在实际耗时校正前的常规预算上。与 UseTimeHistory 同时使用时，KL 校正带来的增幅也不超过原预算的 4 倍。仍受最小/最大时间与绝对期限约束，且触发 ExtendCloseSearch 延长后不再重新校正 |
| CompareConvergingLines | false | 在 VisitLeadEarlyStop 判定中，经过常规预算的 1/8 后，若首位与次席的主要变例在 2 手后或 4 手后合流，则改为与第三位比较 |
| LcbLeadEarlyStop | false | 在经过常规预算的 1/10 且达到最小时间后，即使其他着法各自获得全部预估剩余访问次数、标准误差随之缩小，也仍没有着法能超过 `LowerConfidenceBound` 所选着法的胜率下置信界时，提前结束搜索。这是近似判定：保持当前平均值不变，不考虑所选着法平均值下降的情况。达不到 BestLcbMinVisitsMilli 比例的着法不计入；若存在可能达到该比例的未访问着法，或在访问次数最多的着法获得全部剩余访问后所选着法可能低于该比例，则不结束。若仅有唯一合法着法，则在达到最小时间时结束。仅在基本用时有剩余时生效，且仅可在 BestMoveMode=LowerConfidenceBound 时使用。此判定不使用 CompareConvergingLines；ExtendCloseSearch 在达到常规预算后再判断是否延长 |
| FutileVisitsThresholdMilli | 0 | 在根节点，若某着法的访问次数加上剩余访问次数上限后，仍达不到最多访问着法访问次数的该比例（千分比），则不选择该着法。0 表示禁用。剩余访问次数上限取以下两者的较小值：访问次数上限的剩余量，以及在有时间上限的搜索（含 `go movetime`）中经过常规预算的 1/10 后，根据此前的访问速度和包含 ExtendCloseSearch 可能延长部分在内的剩余预算估算出的次数。PolicyKLTime 之后增加的预算不计入估算。若可选着法只有被排除的着法，则从中选择 |
| UseTimeHistory | false | 将下一次的常规预算除以同一对局中“实际耗时 ÷ 常规预算”的平均值。校正倍率为 0.5~2 倍，且受最小/最大时间限制。在对局开始/结束、着法回退或出现分支时重置。若 GUI 每手仅发送 `position sfen <当前局面>`，历史记录会每手重置，该校正不会生效 |
| CountBatchDuplicateMisses | false | 启用缓存且批次宽度大于等于 2 时，在每次搜索中统计同一批次内与此前 miss 输入相同的行数，并通过 `info string nn_batch_duplicate_misses` 输出。重复行仍会传入推理 |
| ImmediateCacheHits | false | 在批次收集期间，立即展开命中 NN 缓存的叶节点，并将其访问反映到下一次选择中。命中数量不另行补足推理行 |
| ImmediateKnownLeaves | false | 在批次收集期间，立即反映终局、已确定或达到深度上限的叶节点并继续收集。即时反映的数量上限为 1 个批次的宽度 |
| BatchTreePercent | 0 | 每次开始收集批次时，最多收集当前树节点数的指定百分比（1~100%，向下取整，至少 1 行）。0 表示禁用。该上限同时受 `DNN_Batch_Size` 与评估器容量限制 |
| PrefetchRows | 0 | 在每个批次中为预读保留指定行数（需要 `UCT_Threads` 不小于 2、`NNCacheMiB` 不小于 1，且 `PrefetchRows` 小于 `DNN_Batch_Size`，不能与 `StagedExpansion` 同时使用）。叶节点只收集到扣除这些行后的宽度，剩余的行以及叶节点不足而空出的行，按选择分数从高到低向下查找未评估的局面来填充。若要以与不预读相同的叶节点数进行比较，请将 `DNN_Batch_Size` 增加相同的数值。预读结果只登记到 NN 缓存，不改变访问次数和树的统计。启用时，以 `info string nn_prefetch_rows` 显示每次搜索的预读行数。0 表示禁用 |
| ReuseSubtree | false | 若包含手数的起始 SFEN 相同且着法序列延续，则继承实际走出分支的访问统计和主要变例 |
| ReuseSubtreeMaxNodes | 0 | 替换为新根节点时子树节点数的上限。0 表示不限 |
| MovePathSubtreeReuse | false | 当 `ReuseSubtree=true` 时，即使处于 `DrawValueMode=Mover` 模式或子树包含常规重复判定的确定结果，也可复用子树。在串行搜索中，超过容量一半的子树也可纳入复用范围 |
| GraphSearch | false | 将经由不同着法顺序到达同一局面的子节点合并为一个节点，并根据节点自身的评估与按边访问次数加权的子节点胜率重新计算节点胜率。只有经由吃子、打入、升变或步・香・桂移动到达、且盘面与路径上任何局面都不同的子节点按手数共享，其余子节点按之前的着法顺序区分。仅在 `UCT_Threads=1` 时可用，不能与 `CorrectProvenValues`、`PV_Mate_Search_Threads`、`RootChildMateSearchThreads` 同时使用。不沿用搜索树，每步都以新树搜索。键与表（每个节点最多约 110 字节，与 `TranspositionStats` 同用时约 150 字节）计入 `TreeMemoryMB`，因此节点数上限会降低 |
| TranspositionStats | false | 不改变搜索，每次搜索通过 `info string transpositions` 显示新建子节点的局面已在树中的次数、按 `GraphSearch` 规则可共享的次数，经过这些节点的访问次数，因千日手、连续将军、搜索内同一局面或持驹优劣而结束的叶节点数（`path_results`），其中祖先有可共享节点的数量（`below_shared`），以及与该祖先之上的局面一致的数量（`crossing_shared`，其结果可能被其他着法顺序使用）。仅在 `UCT_Threads=1` 时可用。不使用 `GraphSearch` 时，计数所用的键与表（每个节点最多约 150 字节）在创建搜索器时于 `TreeMemoryMB` 之外分配 |
| USI_Ponder | false | 接受 `go ponder` 与 `ponderhit`，并在 `bestmove` 中附带主要变例的应手 |
| Stochastic_Ponder | false | ponder 期间回退预计着法，搜索对手行棋的局面 |
| LeafMatePlies | 0 | 在非根未展开局面中，推理前检查的短手数将死上限（0、1、3、5）。0 表示禁用。确认将死的叶节点直接确定为胜 |
| LeafDfpnNodesLimit | 0 | 在非根未展开局面中，推理前执行的 df-pn 节点数上限（0~10000）。0 表示禁用。若同时启用了短手数判定，仅对短手数未发现将死的叶节点执行检查 |
| RootMateSearch | true | 在专用 CPU 线程上与 MCTS 并行执行根节点 df-pn 搜索。若结合对局历史与手数上限确认将死，则采用该首着。在 MultiPV 模式下也仅输出 1 条带 `score mate` 的已证明变例，且不适用认输阈值 |
| RootDfpnNodesLimit | 0 | 根节点 df-pn 的节点数上限。0 表示无上限 |
| RootDfpnTimeMillis | 300 | 在带计时的搜索中，若 MCTS 先结束，则自 `go` 起最长等待 df-pn 至此时间（ms），同时受当前行棋时间上限与绝对期限约束。设为 0、显式指定 `go nodes` 或收到 `stop` 时不额外等待。别名为 `DfPn_Min_Search_Millisecs` |
| DfPn_Hash | 2048 | 根节点 df-pn 使用的置换表大小（1~4096 MiB）。启用时随专用线程一同分配，并在各手之间复用该内存区域 |
| PV_Mate_Search_Threads | 0 | 用于从根节点沿访问次数最多的着法前进、在独立线程中通过 df-pn 检查尚未检查局面（不含根节点）的线程数（0~8）。0 表示禁用。经对照对局历史和手数上限确认的将死，会作为该节点的胜局写入搜索树。已检查标记仅在该手的搜索期间保留。不能与 `CorrectProvenValues` 同时使用。辅助线程与搜索线程、根节点 df-pn 共享 CPU |
| PV_Mate_Search_Nodes | 500000 | 主要变例上每个局面的 df-pn 节点数上限（1~10000000）。置换表根据节点数上限按比例分配 1~1024 MiB |
| RootChildMateSearchThreads | 0 | 按访问次数从多到少，在独立线程中用 df-pn 检查根节点子节点的线程数（0~8）。0 表示禁用。对将死的处理和组合限制与 `PV_Mate_Search_Threads` 相同。与主要变例一侧分开记录已检查标记，同一局面也会按各自的节点数上限进行检查 |
| RootChildMateSearchNodes | 20000 | 每个根节点子节点的 df-pn 节点数上限（1~10000000） |

根节点和叶节点的 df-pn 会遍历防守方的所有合法应手，在对局历史和终局规则设置下确认所有分支均构成将死后才会采用。若无法还原分支或耗尽验证预算，则使用 MCTS 的搜索结果。当根节点采用将死结果时，会输出经过验证的最长分支。`LeafMatePlies` 同样会对证明将死的所有分支校验对局规则。判定细节与测量方法请参阅 [rshogi-mcts 的 README](../rshogi-mcts/README.zh-CN.md)。

根节点的 df-pn 在 `go ponder` 下也会检查 `position` 指定的局面，并在收到 `ponderhit` 后继续同一次搜索。在随机 ponder 期间，即使找到证明也会继续执行 MCTS：若 `ponderhit` 命中则采用该证明，若预测未命中则丢弃。该证明仅用于当前这一手，返回着法前会先回收已提交的推理。早期版本中 `RootDfpnTimeMillis=0` 用于解除该选项设定的时间上限，在带计时搜索中以“常规预算与绝对期限两者较小值的一半减去已耗时”作为上限；现在则表示 MCTS 结束后额外等待时间为 0，MCTS 运行期间 df-pn 仍会并行执行。

当 `ReuseSubtree=true` 时，GUI 通过 `position` 发送起始局面及之后的全部着法。`go nodes N` 指定本次新增的已完成访问次数上限。`UCT_NodeLimit` 适用于包含继承部分在内的根节点已完成访问次数，对 ponder 和 infinite 同样生效。若仅继承部分就已达到上限，则直接根据该根节点的信息返回结果。`info nodes` 与 NPS 基于本次新增的已完成访问次数计算，而候选着法比较会包含继承部分。启用 `DebugMessage=true` 时，会输出继承访问次数以及各搜索器按丢弃原因分类的累计统计。

复用子树要求包含手数的起始 SFEN、截至上一次的着法序列以及对局/配置世代均保持一致。引擎会沿新增着法定位子树；若出现着法分支、回退或目标分支尚未展开，则新建根节点。在 `DrawValueMode=Root` 模式下，或常规重复判定启用了 `TwofoldRepetition=true` 或 `HandRepetitionMode` 时，历史延长后的局面会新建根节点。在默认复用方式下，若为 `DrawValueMode=Mover`，或子树中存在由常规千日手、连续将军确定的结果，也会新建根节点。

启用 `MovePathSubtreeReuse=true` 后，即使处于 `DrawValueMode=Mover` 模式或子树中存在常规重复判定的确定结果，也可以复用。无论哪种方式，在将分支替换为新根节点时，若子树节点数超过 `ReuseSubtreeMaxNodes` 设定的正值上限，都会丢弃该子树。常规 ponder 的 `ponderhit` 从同一根节点继续搜索时不受此上限约束。默认值 0 表示不对节点数施加额外限制。共享搜索仅在启用了 `ReuseSubtreeMaxNodes` 或 `BatchTreePercent` 时统计节点数。

在共享搜索中，下一次搜索开始时会将推进到的分支设为新根节点，继承访问统计与证明结果，并将树的其余部分交给释放线程处理。即使触发超时或 `stop`，也会先完成根节点切换，仅跳过后续额外搜索。常规 ponder 收到 `ponderhit` 时从同一根节点继续；随机 ponder 则将根节点切换至对应应手的节点。已提交的推理会在搜索汇合前完成回收。

在 `UCT_Threads=1` 下，采用默认复用方式时，若子树的节点数或边数超过各自容量的一半，则新建搜索树进行搜索；而当 `MovePathSubtreeReuse=true` 时，直至满容量的子树均可纳入复用范围。重整在下一次搜索的准备阶段执行；若因触发常规预算的一半、最小思考时间、`stop` 或 `ponderhit` 期限中的任一条件而中止重整，则在剩余时间内新建搜索树进行搜索。若因容量不足而停止，则返回已完成部分的结果并丢弃该树。

启用 `HistoryWindowRepetition=true` 后，会连同对局历史一起，按由近及远的顺序检查前 4、6、…、16 手，一旦发现相同局面或持驹分出优劣的相同棋盘局面即确定结果。相同局面首次再现判为和棋，连续将军方判负；相同棋盘局面下，持驹占优判胜、劣势判负。对于新建的非根叶节点，会优先判定手数上限；若历史窗口内无匹配项，则继续执行宣言胜或无合法着法等局面判定。重复判定完全在历史窗口内完成，不再执行常规四次相同局面判定、`TwofoldRepetition` 或 `HandRepetitionMode`。短手数将死判定以及根节点/叶节点的 df-pn 证明验证也采用与 MCTS 相同的终局判定逻辑。该重复设置及其确定结果不会妨碍子树复用。若因重复而终止的叶节点在实战中被实际走出，引擎会以该局面作为根节点重新展开。

根节点专用的 cpuct 与 FPU 系数每次在新根节点选择时都会应用。节点中累计的价值、平方偏差与已选先验概率之和不包含这些系数，因此可以直接继承。访问分布的 KL 以新根节点各着法的访问次数作为初始基准。时间预算每次均重新计算，对局中的实际耗时记录遵循 `UseTimeHistory` 的规则。

`Draw_Ply` 是 `MaxMovesToDraw` 的别名。`setoption` 对这两个名称均按相同的范围和单位接受设置，并以最后一次成功接受的值为准。`usi` 响应中仅声明主名称。

当模型文件为 `model.onnx` 时，配套配置文件名为 `model.onnx.ini`。该文件采用 UTF-8 编码（可带 BOM），每行一项，例如 `Softmax_Temperature=174`；空行及以 `#` 开头的行会被忽略。通过 `setoption` 显式指定的设置（含别名）优先级更高，实际生效的值可通过 `info string 名称=值` 查看。若出现未知选项名、取值错误（包括与显式指定重复的行），或在配套配置文件中指定模型路径或加载开关，均会报错，且该文件中的所有设置都不会生效。若文件不存在或禁用了加载，则使用显式指定值与引擎默认值。

在 `BestMoveMode=VisitGatedQ` 下，确定胜优先级最高，确定和棋与未确定同属中间档，确定负排在最后。当根节点结果未确定且基准着法为中间档的已访问着法时，会在同档候选着法之间进行比较。基准着法为中间档中访问次数最多者，访问次数相同时取 Q 值更高者。Q 为根节点行棋方视角下的访问价值平均值（胜为 1、负为 0），确定和棋则采用对应设置的和棋价值。

设 d 为候选着法与基准着法的 Q 值之差乘以 2 并裁剪至 0~1 后的值，则所需访问比例为 `max((1 − d)^指数, 下限)`。仅当候选着法的访问次数严格大于最多访问次数与该比例的乘积时，才切换至 Q 值更高的着法。根节点访问次数少于 100 时默认使用指数 25、下限 0.325；100 次及以上时使用指数 40、下限 0.18。

在 `BestMoveMode=LowerConfidenceBound` 下，档位与基准着法与 VisitGatedQ 相同，但当多个着法访问次数并列最多时，基准着法取先验概率较高者而非 Q 值较高者。对同档中访问次数不低于基准着法访问次数 BestLcbMinVisitsMilli / 1000 倍的候选着法，比较 Q 减去 k × 标准误差得到的下置信界，选取最大者（k 为 BestLcbStdevsMilli / 1000）。下置信界相同时，按访问次数、先验概率的顺序保留排位较高的着法。标准误差在 Fixed 下为 `0.25 / √(访问次数 + 1)`，在 Measured 下为由子节点价值平方和求出的方差除以访问次数后的平方根。为避免少量访问时方差塌缩为 0，Measured 以权重 `1 / 访问次数²` 混入胜率范围内最大的方差 0.25，子节点没有统计时标准差取 0.5。确定和棋的着法宽度为 0。价值平方和仅在 Measured 时保存在单独的区域中，因此树的容量上限不变。

从根节点行棋方视角来看，候选着法的胜率在确定胜时为 1.0，确定负时为 0.0，其余情况为已完成访问的平均值。换算为 `score cp` 时，会将胜率限制在 0.001~0.999 之间。

提前结束与延长仅在尚有剩余基本用时的计时搜索中生效，不适用于指定访问次数、固定时间、无限制搜索及纯读秒模式。指定访问次数且同时附带计时参数时，也采用固定公式。固定公式的最小时间为 0，当基本用时与读秒并用时，可能会在进入读秒前提前结束。

绝对期限自搜索开始起算，仅从“剩余基本用时 + 读秒”中扣除 `MoveOverhead`。`NetworkDelay` 在按手数分配时间的公式内部扣除。延长后的时间仍受分配公式的最大时间与绝对期限约束。

`Cumulative` 从父节点平均胜率中减去“系数 × 累计先验概率的平方根”，下限为 0。父节点平均胜率的分母通常为已完成访问次数，当 `OutgoingVisitStats=true` 时为已完成访问次数与虚拟访问次数之和。

累计先验概率也会计入对同一着法的重复选择。在批次收集期间，若因访问预约无法进入子节点而退回一层在父节点重新选择，也会累加所选着法的先验概率。取消预约后累计值仍会保留。直接选择确定胜着法或无候选着法时不进行累加。

`Visited` 对每条已有已完成访问的边仅计入一次先验概率，并直接使用降低后的值。`FpuReductionMilli` 与 `RootFpuReductionMilli` 均按胜率尺度的千分比指定。

搜索系数为 `初始值 + factor × ln(1 + (N + offset) / base)`。其中 N 为包含预约在内的父节点访问次数，启用 AddOne 时 offset 为 1。未启用 `RootHasOwnCpuct` 时，根节点使用与内部节点相同的设置。

标准差校正会将探索项乘以 `1 + scale × (标准差 / 先验值 − 1)`。已完成访问不超过 1 次时倍率为 1。标准差以胜率 0.5 为原点、每次访问权重为 1 计算得出。在串行搜索中，除 `TreeMemoryMB` 对应的 arena 外，启用相应功能时每个最大节点槽位还需额外分配 4 字节用于累计 FPU、8 字节用于标准差校正。

支持 `go nodes`、`go movetime`、`go btime/wtime` 与 `binc/winc`、`byoyomi`、`go infinite`、`stop`。思考时间自收到 `go` 时起算，包含回收上一次搜索、模型初始化及根节点准备的耗时。nodes 为已完成的 MCTS simulation 次数。在 `RootMateSearch=true` 且存在将死的局面下，受 df-pn 与 MCTS 结束先后顺序的影响，`go nodes N` 下的访问次数或所选着法可能会有所变化。depth 为主要变例的长度。串行搜索中的 hashfull 取节点与边 arena 使用率中的较大者，以千分比显示。评估请求次数输出在 `info string evaluations` 中，实际 backend 调用次数输出在 `nn_calls` 中，缓存命中次数输出在 `cache_hits` 中，缓存分配字节数输出在 `cache_bytes` 中。

当 `DNN_Batch_Size > 1` 时，单个工作线程会预约多个未评估的叶节点并进行批量推理（`InferenceSlots=1` 时为同步推理，设为 2 及以上时的行为见后文）。
`ImmediateCacheHits`、`ImmediateKnownLeaves` 与 `BatchTreePercent` 仅在 `DNN_Batch_Size` 大于等于 2 时生效。
`ImmediateCacheHits` 同时要求 `NNCacheMiB > 0`。缓存命中会计入本次收集宽度，而已知叶节点可另行即时反映至相同宽度。两者同时启用时，单次收集最多可即时反映相当于收集宽度 2 倍的叶节点。
首次根节点评估为单局面；此外，受访问次数、时间、stop 及同时可选叶节点数等因素影响，也可能产生较小的批次。
`DNN_Batch_Size` 仅为上限值，并不强制每次推理都达到该局面数。访问预约与已完成访问次数分开统计，`go nodes` 及报告的 nodes 均采用已完成的 simulation 次数。
由于批量搜索在评估前的访问预约会改变叶节点选择顺序，因此不保证与相同 nodes 下的标量搜索在 bestmove、PV 或 value 上一致，也不保证速度或棋力必然提升。默认值为 1，保持标量路径。

当 `OutgoingVisitStats=true` 时，节点的访问次数与胜率之和仅汇总从该节点走棋得到的结果。叶节点的首次评估结果返回给对应的出发边。根节点的首次评估也不计入 `go nodes`，`info nodes` 显示经由根节点出边产生的新增已完成访问次数。与 `FpuMode=Cumulative` 组合使用时，FPU 会将走棋结果之和除以已完成访问与虚拟访问之和，再按累计先验概率降低；在此组合下，当结果之和为 0 时，FPU 为 0。

当 `StagedExpansion=true` 时，将着法按先验概率降序排列，父节点每被访问一次，就把 1 个席位分给「权重除以（已得席位数 + 1）」最大的着法。席位分给尚未成为选择候选的着法时，该次访问进入该着法；否则仅在候选着法之间以 PUCT 比较。未访问的着法不会通过 FPU 与候选竞争。从父节点发出的选择次数包含等待推理的虚拟访问。若候选因已确定胜负等原因无法进入，即使席位尚未轮到，也会将下一个着法加入候选。若候选只是在等待推理，则不加入下一个着法，按与其他等待推理的叶节点相同的方式处理。

用 `RootExpansionTemperature` 指定温度 T 后，根节点的先验概率变为 `prior^(w + (1 - w) / T)`（w 为根节点胜率）。胜率越低 T 的作用越强；T > 1 时先验概率会变得更平坦。当 `StagedExpansion=true` 时仅用于席位分配的权重，不改变 PUCT 的先验概率；当 `StagedExpansion=false` 时，将重新归一化后的值用作根节点 PUCT 的先验概率。

当 `DiscardPendingLeafCollisions=true` 时，等待推理的叶节点也会纳入选择范围，发生碰撞的尝试会连同整条路径一并丢弃。该路径上的虚拟访问在批次推理完成前会一直计入 Q 的分母和探索项。缓存命中与已知叶节点会即时反映，并与碰撞一样各自消耗 1 次尝试。例如，当 `DNN_Batch_Size=128` 时最多尝试 128 次。同时系统会统计有效预约数，以避免超过指定的已完成访问次数。在 `UCT_Threads=1` 下，即使 `InferenceSlots` 大于等于 2，也仅由单线程负责操作搜索树，推理结果按提交顺序写回。

在批次收集期间，若根节点结果已确定，则会取消尚未提交的推理行。此外，由于在 `DrawValueMode=Fixed` 下内部节点的和棋也会被确定，搜索可能会早于 `go nodes` 上限提前结束。

仅在启用批量推理时，会额外输出一行 `info string`，包含 `nn_positions`（送入 backend 的局面数）、`nn_batch_limit`（设定的上限）、`nn_batch_mean`（nn_positions / nn_calls，调用 0 次时为 0）、`mcts_batch_workspace_bytes`（预约、输入、输出缓冲区）及 `cache_batch_workspace_bytes`（cache wrapper 的批次缓冲区）。缓存命中次数按局面数统计。原有的 `info string nn_calls ... cache_hits ... cache_bytes ...` 输出格式保持不变。

`DNN_Batch_Size > 1` 时，`info string nn_batch_rows 1:2 3:5` 按行数升序列出所有槽位合计的「行数:推理次数」。缓存命中、终局和冲突不占行。没有推理时仅显示字段名。设置 `DiscardPendingLeafCollisions=true`、`DNN_Batch_Size=48`、`MaxBatchRows=32` 后，尝试 48 次或收集到 32 行就结束收集，预读行从这 32 行中预留。执行宽度和补齐设置不变。

`NNCacheStorage=LegalMoves` 在保持完整输入比对的前提下，将每条缓存压缩为合法着法的 label、乘以温度前的 logit 及 value，在相同的 `NNCacheMiB` 下可容纳更多条目。搜索读取到的数值与 FullPolicy 一致，但由于按写入顺序进行的环形缓冲区替换行为会发生变化，命中次数不会与 FullPolicy 完全一致。

`GpuProvider=DirectML` 需要将包含 DirectML 的 Windows 版 ONNX Runtime（`onnxruntime.dll` 与 `DirectML.dll`）路径指定给 `ORT_DYLIB_PATH`，可在非 NVIDIA GPU 上运行。此时 TensorRT、`CudaTF32` 及面向 CUDA 的构建 feature 均不生效。DirectML 不支持的算子由 ONNX Runtime 在 CPU 上执行。

启用 `TensorRTCachePerConfiguration=true` 时，缓存子目录名根据 `.onnx` 文件内容哈希、CUDA Runtime 报告的 GPU 产品名称、`DNN_Batch_Size`、输入格式、精度设置以及 ONNX Runtime 构建信息哈希生成，更换模型、GPU、`DNN_Batch_Size` 或 ONNX Runtime 时不会误加载旧引擎。由于 TensorRT 版本、CUDA 版本、驱动版本及位于 `.onnx` 外部的权重文件未计入目录名中，更改这些项目时请更换 `TensorRTCacheDir`。

启用 `TensorRTGraph=true` 后，CUDA Graph 会话使用行数固定为 `DNN_Batch_Size` 的专用引擎。该引擎与可变批次引擎分目录缓存，因此首次使用时会重新构建专用引擎，无法复用此前的缓存。

指定 `TensorRTBatchProfiles` 后，引擎会选择能够容纳当前输入行数的最小上限，并使用针对该上限优化的会话对实际行数进行推理。由于每个区间（包括末尾直至最大批次的区间）都会为每个推理槽位创建独立的 TensorRT 会话，模型加载时间与 GPU 内存占用会随“区间数 × `InferenceSlots`”增加。无论 `TensorRTCachePerConfiguration` 取值如何，缓存都会按全部上限组合及各区间分别保存。

在 TensorRT 中使用经 `compact_basic_onnx.py` 转换的 u8 模型时，假定整个计算图均由 TensorRT EP 执行。开头的 Cast/Expand 算子受 TensorRT 支持。若计算图被切分，导致动态形状的中间张量作为 TensorRT EP 的输入，可能会造成会话构建失败。

`TensorRTTimingCache` 用于缩短第 2 个及后续引擎的构建时间。使用 timing cache 构建的引擎与未使用时在各层实现的选择上可能不同，因此输出结果的末位数字不一定完全一致。引擎的保存路径按 timing cache、上下文内存共享与 LayerNorm FP32 的组合分别划分。请仅放置由可信机器生成的 timing cache 文件。

在 `USI_Ponder=true` 下接收到的 `go ponder` 会暂缓计时，待收到 `ponderhit` 后再启动常规时间预算；收到 `stop` 时会立即停止搜索并返回着法。启用 `USI_Ponder=true` 时，会将主要变例的第 2 手作为 `bestmove` 的 `ponder` 项输出。启用 `Stochastic_Ponder=true` 时，会回退 `position` 的最后一手来搜索对手行棋的局面，并在命中时推进该着法；若着法序列为空，则退化为常规 ponder。两者默认均为 false。ponder 期间收到 `isready` 会在不中断搜索的情况下返回 `readyok`。搜索对手行棋的局面期间不会输出搜索过程中的主要变例。命中时即使 `ReuseSubtree=false`，也会将预计着法的分支继承到本次搜索中；若希望预测未命中后也继续复用对手行棋的搜索树，请设置 `ReuseSubtree=true`。

本引擎不支持开局库、`go depth`、`go mate` 及 `go searchmoves`。遇到不支持的 go 参数时不会静默忽略，而是直接报错。`go infinite` 即使搜索树已满或到达终局，也会等待 stop 后才返回 bestmove。常规 go 则可能因触及内存上限而提前结束。

在 GUI、现有 tournament 工具或 CSA 客户端中，本引擎可作为普通的外部 USI 引擎使用。请将 `DNN_Model` 等作为独立 USI 选项进行配置，无需指定 NNUE 的 EvalFile 或 edition。为保留局面的着法历史，请传入 `position startpos moves ...` 或起始 SFEN 加 moves。

`isready` 会在完成模型加载与一次 warmup 后返回 readyok。引擎不会将内部和棋评估作为 USI 终局通知发送；当根节点存在合法着法时会返回兜底着法，因此请确保对局总手数上限和千日手裁定与对局管理端保持一致。

当 `DNN_Batch_Size > 1` 时，除标量 warmup 外，还会跳过缓存去重，对指定的最大批次执行一次推理后再返回 readyok。模型的所有 input/output 均需支持动态批次。若为固定批次模型、最大批次推理失败或内存分配失败，均会明确报错，不会尝试回退到 CPU、切换精度或缩小批次大小重试。修改选项时，引擎会先对运行中的搜索执行 stop / join，随后销毁模型、缓存与搜索器，并在下一次 isready / go 时重新创建。搜索期间收到的 isready 不会重建正在运行的会话。

在 `UCT_Threads=2..8` 下，多个工作线程会同时对同一棵树执行选择与展开。当 `WorkerBatches=2` 时，线程在一边将一个批次送往推理的同时，在另一个批次中收集叶节点；当 `WorkerBatches=1` 时，各工作线程直接将批次提交至空闲推理槽位，待收到完成通知并将结果写回搜索树后再收集下一批叶节点。批次工作区与叶节点将死搜索器会在后续搜索中复用。
等待推理的叶节点上限为 `UCT_Threads × WorkerBatches × DNN_Batch_Size`。等待中的叶节点越多，尚未反映到树中的评估结果就越多，相同访问次数下的搜索质量可能会随之下降。
此模式要求 `DNN_Batch_Size > 1` 且 `InferenceSlots=2..8`，并且不可与 `CorrectProvenValues=true` 同时使用。
即使访问次数相同，线程间的处理顺序差异也可能导致着法或评估值不同。
每个节点的出边存放在连续数组中，子节点由与对应边下标相同的子槽位独占持有。搜索结束后的 `isready`、`usinewgame`、`gameover` 及配置更改均会将旧根节点移交给释放线程。常规搜索期间的 `isready` 会推进复用世代，而 ponder 期间的 `isready` 会维持当前搜索与世代并返回 `readyok`。

共享搜索中的 `TreeMemoryMB` 是活跃与待释放的节点、边数组及子节点所有权槽位合计的安全上限。默认值 `0` 取物理内存与可获取的运行环境内存上限两者较小值的一半；若无法获取，则使用 4096 MiB。若下一次分配将超出上限，则停止展开并返回本手已完成部分的结果。可通过 `info string evaluations` 中的 `shared_memory_limit` 确认是否因触及上限而停止。如需沿用旧版默认值，请显式指定 4096。启用 `DebugMessage=true` 时，会在 `info string tree` 中输出访问次数、搜索树占用字节数及待释放信息。

`InferenceSlots` 是全体工作线程共用的并发推理数量上限。实际可并发执行的数量为 `UCT_Threads × WorkerBatches` 与 `InferenceSlots` 中的较小值。
每个槽位使用独立的推理会话。在 `WorkerBatches=1` 且 `InferenceSlots >= UCT_Threads` 时，所有工作线程可同时发起推理。`UCT_Threads=4` 搭配 `InferenceSlots=2` 同样有效，槽位占满时会等待空闲。
`InferenceThreads` 是每个推理会话内部使用的 CPU 线程数。

`InferenceSlots=1` 与以往相同，在搜索线程内同步执行推理。设为 2 及以上时，会为每个槽位分别创建使用相同模型、配置和设备的推理会话。由于在 `isready` 阶段会按顺序完成各会话的创建与 warmup，各会话可共享同一个 `TensorRTCacheDir`。会话及输入输出缓冲区的内存占用会随槽位数增加。
将其与 `DNN_Batch_Size=1` 同时使用会在 `isready` / `go` 时报错。启用 `TensorRTGraph=true` 时，会为每个槽位创建 CUDA Graph 会话，并在 `isready` 的 warmup（执行数次满额批次）期间完成 capture。这基于 ONNX Runtime 的 TensorRT EP 在常规执行 1 次后进行 capture 的行为（已在 ONNX Runtime 1.24 上验证）。

在 `UCT_Threads=1` 下，搜索树的更新以及 NN 缓存的查询与写入均由搜索线程执行，推理结果按提交顺序写回。因此，在相同的初始状态、槽位数和固定访问次数下，搜索结果不会因工作线程完成顺序不同而变化。
因停止或超时等原因结束搜索时，会先回收所有已提交的推理再返回结果，因此从 `stop` 到 `bestmove` 之间需要等待已提交推理的剩余执行时间。
`info string nn_calls` 与 `nn_positions` 为全部槽位的汇总值。

`NNCacheMiB` 会对所选格式的完整输入进行比对，保存应用合法着法过滤和 temperature 之前的原始输出。无论 `ReuseSubtree` 如何设置，缓存在同一对局内均会保留，并在收到 `usinewgame` / `gameover` 或修改选项时销毁。由于在 `isready` 阶段就会分配并初始化指定容量，因此需要占用相应的常驻内存。该上限涵盖 key、输出、元数据和特征缓冲区，不包含分配器管理区域以及模型、ORT 和搜索树占用的内存。该机制旨在保证固定访问次数下的结果一致；在限时搜索下，已完成访问次数可能会有所变化。

`UCT_Threads=1` 时的 `TreeMemoryMB` 为 node / edge arena 的内存预算，0 解析为 4096 MiB。每条边占用 40 字节，中盘局面下每 1 GiB 大约可容纳 25~30 万个节点。除此之外，视所启用功能而定，用于累计 FPU、标准差、胜负证明及叶节点将死记录的附加数组，每个最大节点槽位最多还需额外占用约 24 B。
在 Windows 默认分配器下，预留这部分容量时即会计入内存提交量。若在对局工具等场景下同时运行多个引擎，请为每个引擎显式指定 `TreeMemoryMB`。

MCTS 的批次工作区与缓存的批次工作区分别独立统计，额外叠加在 `TreeMemoryMB` 和 `NNCacheMiB` 预算之外。`mcts_batch_workspace_bytes` 包含全部槽位的叶节点、路径及输入输出缓冲区；在串行搜索中，还包含随 arena 上限分配的访问预约区域。
共享树搜索将访问预约内置在节点和边中，批次工作区统计的是各工作线程的批次与搜索工作区之和。
在 `UCT_Threads=1` 下，无论是同步批次模式还是多槽位模式，都只在节点和边加入搜索树时逐步初始化对应的预约元数据。
多槽位模式不单独分配缓存专用的批次工作区，而是复用各槽位的缓冲区。
即使 `NNCacheMiB=0` 也需要 MCTS 的批次工作区。在默认的 `DNN_Batch_Size=1` 下，两者均为 0 B。

`stm-tokens-v1` 模型接收 int64 类型的 `tokens:[B,96]`，并返回相同的 policy2187 / value1。构造输入时，会将棋盘的 81 个格子和 14 个持驹计数项按行棋方视角归一化，并在末尾附带指示原始先手/后手的 token。输入不包含对局历史记录，千日手和连续将军等裁定由搜索侧负责。模型元数据中必须包含以下 3 项；若遇到未知格式、元数据不一致或 shape/dtype 不匹配，均会导致加载报错。

| 元数据 | 值 |
|---|---|
| rshogi.input_format | stm-tokens-v1 |
| rshogi.policy_format | direction-destination-2187-v1 |
| rshogi.value_format | stm-expected-score-sigmoid-v1 |

`stm-tokens-v2-attacks`、`stm-tokens-v2-position`、`stm-tokens-v2-attacks-position` 模型接收 u8 类型的 `tokens:[B,W]`。前 96 列与 `stm-tokens-v1` 的 token 相同，其后依次为 6 列全局局面特征（包含 `position` 的格式）和 81×33 列逐格的攻击范围与受攻状态特征（包含 `attacks` 的格式）。受攻状态特征表示该格棋子是否受到对方攻击、是否受到对方攻击且没有己方保护，以及是否攻击对方两枚以上非步兵棋子。元数据中的 `rshogi.input_format` 填写格式名，其余两项的值与 `stm-tokens-v1` 相同。全局局面特征中，入玉宣言所需点数由 `EnteringKingRule` 生成，距和棋的手数由 `MaxMovesToDraw` 生成，因此请设为与训练时相同的值。距和棋的手数也会纳入推理缓存的匹配条件。

value 为行棋方的期望得分（胜 1、和棋 0.5、负 0）。请确保模型的训练规则与 `EnteringKingRule` 等设置保持一致。token 格式的模型定义与导出方法请参阅 [Python 包](../../python/rshogi-dl/README.md)。现有工具的基本格式专用 API 不接受 token 模型。

`TensorRT=true` 需要支持 GPU 的 ONNX Runtime 以及与其 TensorRT execution provider 对应的 NVIDIA TensorRT 库。token 输入与基本格式输入（`input1`、`input2`）的模型均可使用，模型的输入格式会在加载前根据元数据自动判定。请将 `Device` 设为 CUDA device id。TensorRT 未接管的算子会交由 ONNX Runtime 的 CUDA 等后端执行。TensorRT FP16 与常规 CUDA 的推理数值可能存在差异。

首次 `isready` 会针对 1~`DNN_Batch_Size` 的输入构建 TensorRT 引擎。若需在多进程环境中使用，请先使用模型、配置和 GPU 完全一致的单进程生成缓存。若变更了模型内容（包括同名替换模型）、profile 设置、ONNX Runtime 或 TensorRT 版本，或者更换了 GPU，请指定新的缓存目录。

`TensorRTGraph=true` 适用于基本格式（float / u8）和 token 格式，需要 `TensorRT=true`、`DNN_Batch_Size > 1` 以及 CUDA 12 runtime（Linux 为 `libcudart.so.12`，Windows 为 `cudart64_12.dll`），且整个模型必须能完全分配给 TensorRT 执行。引擎会为满额批次分配专用会话与 GPU 缓冲区；即使计入 `NNMinBatchSize` 补齐后仍未满额的批次，则会交由常规 TensorRT 会话执行。启用 `TensorRTPadToGraph=true` 时，会通过复制首行局面将批次补满，但仅返回真实局面的输出。增大执行宽度时，同一局面的推理数值也可能出现差异。由于该模式需要额外的 VRAM，在多个引擎共享同一 GPU 时尤其需要留意速度与内存占用。

`CudaTF32` 接受 `true` / `false`，变更该设置时会重建模型与缓存。若需严格比对 FP32 输出，请设置 `CudaTF32=false` 与 `TensorRT=false`。由于 runtime 的默认精度可能允许启用 TF32，即便同样采用 float32 输入输出，结果也可能与 CPU 存在差异。

处理 `quit` 时会向搜索发出停止指令，并最多等待工作线程 250 ms。
退出流程设有 500 ms 时限，在剩余时间内会尝试刷新标准输出与标准错误。
推理会话与搜索树的资源回收交由操作系统处理。USI 响应按行刷新。
由于 USI 协议不要求对 `quit` 作出响应，收到 `quit` 后尚未输出的 `bestmove` 等内容可能会被丢弃。
标准输入遇到 EOF 时，会停止并汇合搜索线程、销毁会话。在 Unix 系统上，刷新标准输出与标准错误后会调用 `_exit`，以绕过 ORT 的进程级退出清理。
若退出前检测到致命错误，将返回非 0 退出码。

### 行棋开始诊断

启用 `DebugMessage=true` 时，会在正式搜索的 `bestmove` 之前输出一行 `info string turn_start`。其中 `mode` 表示模式：常规搜索为 `go`，常规 ponder 命中/未命中为 `ponder_hit` / `ponder_miss`，随机 ponder 为 `stochastic_hit` / `stochastic_miss`。miss 在停止旧 ponder 并执行下一次 `go` 时输出；仅 ponder 单独结束时不会输出该行。

```text
info string turn_start mode=stochastic_miss ponder_go_us=-50000 ponderhit_us=- stop_us=0 position_us=100 go_us=120 stop_notified_us=90 old_inference_ready_us=410 old_apply_us=455 join_us=500 root_prepare_us=580 root_ready_us=850 first_leaf_us=930 first_submit_us=1000 first_ready_us=1400 root_transition_us=12 inherited_visits=72 go_wait_us=380 go_prepare_us=350 start_to_ready_us=1280 old_inference_wait_us=320 search_stop_us=- inference_status=ok old_inference_status=ok
```

各时间字段均为由单调时钟采集的微秒级相对值。基准时刻分别为：常规搜索以收到 `go` 为基准，hit 以收到 `ponderhit` 为基准，miss 以收到前序 `stop` 为基准；若 miss 省略了 `stop`，则以收到 `go` 为基准。早于基准的时刻显示为负值，无对应事件的字段显示为 `-`。

| 字段 | 含义 |
| --- | --- |
| `ponder_go_us`、`ponderhit_us`、`stop_us`、`position_us`、`go_us` | 收到对应输入的时刻。`position_us` 仅在伴随旧搜索汇合的行棋时记录 |
| `stop_notified_us`、`old_inference_ready_us`、`old_apply_us`、`join_us` | 向旧搜索发送停止通知、通知后最后一次推理完成、最后一次将结果写回搜索树以及旧搜索线程汇合的时刻 |
| `root_prepare_us`、`root_ready_us` | 开始比对历史与准备搜索树的时刻，以及根节点确定的时刻 |
| `first_leaf_us`、`first_submit_us`、`first_ready_us` | 开始选择首个叶节点、首次提交新推理以及该次推理成功的时刻。在同步标量推理中，以紧接在调用评估器之前的时刻为提交边界（包含评估器内的输入生成）；在槽位模式下，以紧接在开始向通道提交之前的时刻为界。命中缓存时不会记录推理时刻 |
| `root_transition_us`、`inherited_visits` | 确定共享树根节点并将旧根节点移交释放线程所耗费的时间，以及所确定根节点的继承访问次数 |
| `go_wait_us`、`go_prepare_us` | 收到 `go`（hit 时为 `ponderhit`）时剩余的旧搜索汇合等待时间，以及从“收到命令”与“旧搜索汇合”两者中较晚时刻起至根节点确定的准备时间 |
| `start_to_ready_us` | 从收到 `go`（hit 时为 `ponderhit`）起至首次提交的推理完成为止的耗时 |
| `old_inference_wait_us` | 从发送停止通知起至旧搜索最后一次推理完成的耗时。若被统计的旧搜索在停止后没有已完成的推理，则为 `0` |
| `inference_status`、`old_inference_status` | 分别对应本次搜索与旧搜索：若存在推理提交或执行失败则为 `failed`，全部成功则为 `ok`，未提交推理则为 `-` |
| `search_stop_us` | 终止本次搜索（即输出本行的搜索）的 `stop` 接收时刻 |
