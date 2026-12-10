<!-- i18n-source: aba61945e5f0abb25e150072f9ba348bd7f936a5 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-dl-usi

这是一款使用 policy/value 模型的 MCTS USI 引擎。需要 basic 格式或 `stm-tokens-v1` 格式的 ONNX 模型，以及支持 ONNX Runtime API 24 的共享库。模型未随附在仓库中。

```bash
cargo build --release -p rshogi-dl-usi --features onnx
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/rshogi-dl-usi
```

用于将 policy 输出的有限性检查切换为非短路遍历的对比用 feature 是 `--features onnx,policy-validation-reduction`。默认禁用，对 NaN 和无穷大的拒绝条件不变。

若要使用 pinned host memory 接收 CUDA 推理结果，请指定 `--features onnx,cuda-pinned-output`。默认禁用。

若要在基本 plane 输入的 CUDA 推理中使用单局面专用会话，请指定 `--features onnx,cuda-basic-single-row-session`。当 `DNN_Batch_Size` 设为 2 或更大时，初始化时会再次加载模型，这会影响启动时间和内存使用量。

global allocator 默认为 [mimalloc](https://github.com/microsoft/mimalloc)。由于 `libmimalloc-sys` 需要构建 C 源码，因此需要 C 编译器。如需与系统分配器进行对比，请使用 `--no-default-features --features onnx` 进行构建。

在 Windows 上，请将共享库替换为 `onnxruntime.dll`，将可执行文件替换为 `.exe`。所需的 CUDA / cuDNN 等依赖库也请按照 runtime 的规范进行部署。

启动后的配置示例如下。

```text
usi
setoption name DNN_Model value /path/to/model.onnx
setoption name Device value 0
isready
position startpos moves 7g7f
go nodes 128
```

`DNN_Model` 指定满足以下规格的模型：input1 为 62 通道，input2 为 57 通道，policy 为 2187 个 logits，value 为经 sigmoid 处理后的行棋方期望得分。不支持的 shape 或非有限输出会报错。

| 选项 | 默认 | 含义 |
|---|---|---|
| DNN_Model | model.onnx | ONNX 模型的路径。相对路径以进程的工作目录为基准 |
| Device | 0 | CUDA device id。-1 表示 CPU。在 `GpuProvider=DirectML` 下表示 DXGI 适配器编号 |
| CudaTF32 | true | 设为 false 可禁用 CUDA TF32。true 则保持 runtime 的默认设置。在 CPU 上无效 |
| TensorRT | false | 使用 NVIDIA TensorRT 的 FP16 运行模型（同时支持 token 输入和基本格式输入） |
| TensorRTGraph | false | 在基本格式（float / u8）和 token 格式下，使用 CUDA Graph 运行满额批次。适用于 Linux 和 Windows 的 CUDA 12 |
| TensorRTCacheDir | 空 | TensorRT 引擎的缓存目录 |
| NNCacheMiB | 0 | raw policy/value 缓存上限（MiB）。0 表示禁用，最大 1024 |
| DNN_Batch_Size | 1 | 单次推理合并的叶节点上限。当 `DiscardPendingLeafCollisions=true` 时表示收集尝试次数的上限。范围 1〜256。1 为 scalar 搜索 |
| InferenceSlots | 1 | 推理槽位数。范围 1〜8。设为 2 或以上时并行执行叶节点收集与多个批次推理 |
| TreeMemoryMB | 0 | 搜索树内存上限（MiB，0〜65536）。共享搜索中 0 表示自动，串行搜索中 0 表示 4096 MiB |
| C_init | 150 | PUCT 初始系数的百分比。150 表示 1.5。范围 1〜10000 |
| Softmax_Temperature | 100 | 合法着法 softmax 温度的百分比。100 表示 1.0。范围 1〜10000 |
| MaxMovesToDraw | 512 | 包含起始局面手数在内的和棋手数上限。范围 0〜100000 手。0 视为 100000 手 |
| MoveOverhead | 50 | 从计时器中扣除的余量（ms） |
| EnteringKingRule | CSARule27 | 现有 core 的入玉宣言规则 |
| FpuMode | Fixed | 未访问着法的价值。Fixed（0.5）、Cumulative（每次选择累加）、Visited（已访问边之和） |
| OutgoingVisitStats | false | 将节点自身评估排除在父节点统计之外，并在 FPU、Q 平均值及 PUCT 访问次数中计入虚拟访问 |
| FpuReductionMilli | 270 | 内部节点 FPU 降低系数的千倍值 |
| RootFpuReductionMilli | 0 | 根节点 FPU 降低系数的千倍值 |
| CpuctLogFactorMilli | 0 | 对数项系数的千倍值。0 表示禁用 |
| C_base | 28288 | 对数项的基准访问次数。范围 1〜1000000。当 CpuctLogFactorMilli 为 0 时不生效 |
| CpuctLogAddOne | false | 在对数项的访问次数上加 1 |
| RootHasOwnCpuct | false | 在根节点使用专用的初始系数与对数项 |
| C_init_root | 150 | 根节点专用 PUCT 初始系数的百分比。范围 1〜10000。仅在 RootHasOwnCpuct 为 true 时生效 |
| RootCpuctLogFactorMilli | 0 | 根节点专用对数系数的千倍值 |
| C_base_root | 28288 | 根节点专用基准访问次数。范围 1〜1000000。仅在 RootHasOwnCpuct 为 true 且 RootCpuctLogFactorMilli 非 0 时生效 |
| RootCpuctLogAddOne | false | 在根节点专用对数项的访问次数上加 1 |
| CpuctStdevScaleMilli | 0 | 按标准差校正搜索系数的比例的千倍值。0 表示禁用 |
| CpuctStdevPriorMilli | 200 | 胜率尺度下标准差先验值的千倍值 |
| CpuctStdevPriorWeightMilli | 2000 | 方差先验值权重的千倍值 |
| UCT_Threads | 1 | 搜索同一棵树的工作线程数。范围 1〜8 |
| WorkerBatches | 2 | 共享树中每个工作线程持有的 batch 数。范围 1〜2。不影响 `UCT_Threads=1` 的串行搜索 |
| Eval_Coef | 600 | 乘在所显示胜率的对数几率上的系数。范围 1〜10000 |
| ScoreFromBestMove | false | 设为 true 时以根节点行棋方视角显示最佳着法的胜率。若最佳着法未访问或本选项为 false，则使用根节点的胜率 |
| PV_Interval | 0 | 搜索过程中输出主要变例的最短间隔（ms）。0 表示仅在结束时输出。正值在每次 simulation 或推理批次完成时检查间隔 |
| MultiPV | 1 | 范围 1〜600。设为 2 或以上时，在搜索途中及结束时显示靠前候选着法的主要变例。优先排列确定胜，确定负排在最后，同级则按访问次数、先验概率排序。每行的 nodes 为对应候选着法的已完成访问次数，nps 为整体搜索速度。每行的 score 由对应候选着法的胜率换算，第 1 行无论 ScoreFromBestMove 如何设置均采用最佳着法的值；若未访问则省略 score。若根节点可宣言胜，则仅输出 1 行常规主要变例 |
| DebugMessage | false | 设为 true 时，在搜索结束时显示根节点所有候选着法的访问次数、先验概率及从根节点行棋方视角看到的胜率 q；未访问着法显示为 q none。行棋开始阶段的耗时显示在 `turn_start` 中 |
| Resign_Threshold | 0 | 认输阈值（千分比，0〜1000）。最佳着法胜率低于阈值时认输。0 表示禁用。未访问时不依据胜率认输 |
| UCT_NodeLimit | 10000000 | 包含继承部分在内的根节点已完成访问次数上限（最大 1000000000）。显式设为 0 表示禁用 |
| LoadModelOptions | false | 设为 true 时，在初始化和 isready 时读取模型同目录下的配置文件 |
| DrawValueMode | Fixed | 和棋的价值。Fixed 恒为 0.5，Mover 依据上一步走棋方选择设定值，Root 依据根节点行棋方选择设定值。Mover 模式下不将和棋作为确定结果向上传播至父节点 |
| Draw_Value_Black / Draw_Value_White | 各 500 | Mover 模式下的先手／后手价值（0〜1000）。走棋方获得设定值，对手获得其补数。根节点本身为和棋时按根节点行棋方的值报告 |
| DrawValueBlack / DrawValueWhite | 各 500 | Root 模式下的先手／后手价值（0〜1000）。根节点行棋方使用设定值，对手使用其补数 |
| HandRepetitionMode | Disabled | 在非根节点上，比较包含根节点之前对局历史在内的最近 16 手中相同棋盘局面的持驹。LeafValue 将持驹占优判为胜、处于劣势判为负以评估叶节点；Proven 还会将该胜负作为确定结果向上传播至父节点 |
| TwofoldRepetition | false | 在包含根节点在内的搜索中，若最近 16 手内再次出现相同局面则判为和棋，若为连续将军则判将军方负。根节点之前的历史沿用常规四次重复判定 |
| HistoryWindowRepetition | false | 将新非根叶节点的重复判定切换为检查前 4〜16 手相同局面或持驹优劣的方式。不再使用常规四次相同局面判定、TwofoldRepetition 和 HandRepetitionMode |
| GenerateAllLegalMoves | true | 设为 false 时，省略步兵、角行、飞车可升变着法的不升变，以及香车进入敌阵第 2 段时的不升变。`position` 命令中的着法序列仍接受全部合法着法 |
| Random_Ply | 0 | 进行随机抽取的最终手数。0 表示禁用。优先采用根节点的确定结果与确定胜着法。抽取时排除确定负的着法，按访问次数、先验概率排序，截取至首个未访问着法或超出容许差值的着法之前，按访问次数的逆温度次幂成比例进行随机抽取。使用操作系统提供的随机数，无法通过指定 seed 复现 |
| Random_Temperature | 10000 | 用于访问次数权重的温度（千分比） |
| Random_Temperature_Drop | 1000 | 每 2 手的温度衰减量（千分比，温度下限为 0.1） |
| Random_Cutoff | 15 | 相对首位着法容许的胜率差（千分比） |
| Random_Cutoff_Drop | 0 | 每 2 手容许差值的衰减量（千分比，容许差值下限为 0） |
| PropagateOutcomeBounds | false | 将子节点的胜负上下界反转后向上传播至父节点，上下界重合时确定该局面。在 Mover 模式下不确定内部节点的和棋 |
| CorrectProvenValues | false | 在结果已确定的节点及其祖先节点上，将历史访问的价值校正为确定值 |
| PreferMateDistance | false | 确定胜着法优先较短步数，确定负着法优先较长步数 |
| BestMoveMode | Visits | 按确定胜、和棋／未确定、确定负的顺序优先。Visits 在结果及有效将死步数条件相同时选择访问次数最多的着法。VisitGatedQ 在根节点结果未确定且基准着法为中间档的已访问着法时，在同档内对超过所需访问次数的候选着法比较 Q 值。不可与 VisitLeadEarlyStop 同用。可与加时及基于访问分布的提前结束同用，这些时间判定仍以访问次数首位为基准。在开局随机抽取生效的手数内优先使用随机抽取 |
| BestQExponent | 40 | `VisitGatedQ` 常规情况下所需访问比例的指数 |
| BestQFloorMilli | 180 | `VisitGatedQ` 常规情况下所需访问比例的下限（千分比） |
| BestQStrictExponent | 25 | `VisitGatedQ` 少量访问时所需访问比例的指数 |
| BestQStrictFloorMilli | 325 | `VisitGatedQ` 少量访问时所需访问比例的下限（千分比） |
| BestQStrictBelowVisits | 100 | `VisitGatedQ` 中，若根节点访问次数低于此值则采用少量访问条件 |
| VirtualLoss | false | 设为 true 时，将 batch 中等待评估的访问临时视为胜率 0 计入边的平均值，以选择正在搜索中的着法 |
| DiscardPendingLeafCollisions | false | 丢弃撞上等待推理叶节点的尝试，并将虚拟访问保留至 batch 结束。将 `DNN_Batch_Size` 作为尝试次数的上限 |
| GpuProvider | CUDA | `Device` 大于等于 0 时的执行提供程序。可选 CUDA 或 DirectML（仅限 Windows） |
| TensorRTCachePerConfiguration | false | 设为 true 时，按模型内容、GPU 名称、`DNN_Batch_Size`、输入格式、精度及 ONNX Runtime 构建版本将缓存分目录存放。需要指定 `TensorRTCacheDir` 以及 CUDA 12 runtime |
| TensorRTTimingCache | false | 设为 true 时，将 TensorRT builder 测得的各层运行时间保存在 `TensorRTCacheDir` 根目录下，供其他模型或不同 `DNN_Batch_Size` 构建引擎时复用。需要指定 `TensorRTCacheDir` |
| TensorRTContextMemorySharing | false | 设为 true 时，在 TensorRT 各执行上下文之间共享工作用 device 内存 |
| TensorRTLayerNormFP32 | false | 设为 true 时，在 TensorRT 的 FP16 引擎中以 FP32 执行 LayerNorm 内的 Pow 和 Reduce。引擎将在名称包含 `layer-norm-fp32` 的子目录中重新构建 |
| TensorRTBatchProfiles | `<empty>` | 基本格式 TensorRT 模型使用的附加批次上限。例如 `16,32,48,64`。需以升序指定大于等于 1 且小于 `DNN_Batch_Size` 的无重复整数，`DNN_Batch_Size` 会自动附加在末尾。留空表示单个 profile。不可与 token 格式及 `TensorRTGraph` 同时使用，否则报错 |
| InferenceThreads | 1 | ONNX Runtime 在单个算子内部使用的线程数。范围 1〜256。用于多核执行 `Device=-1` 的 CPU 推理 |
| NNCacheStorage | FullPolicy | 每条缓存保存的 policy 内容。FullPolicy 保存全部 2187 项，LegalMoves 仅保存合法着法 |
| NNMinBatchSize | 1 | 最小执行批次宽度（1〜DNN_Batch_Size）。不足的行通过复制同一局面补齐，但仅使用真实局面的输出 |
| TensorRTPadToGraph | false | 启用 TensorRTGraph 时，将不满额的批次也补齐至 DNN_Batch_Size 行并通过 CUDA Graph 执行，丢弃补齐行的输出 |
| MoveHorizonTime | false | 根据手数和 MaxMovesToDraw 计算最小、最佳和最大思考时间。false 时采用固定公式：剩余时间的 1/30 加上加秒和读秒 |
| NetworkDelay | 400 | 按手数分配时间公式中的通信余量（ms） |
| NetworkDelay2 | 1400 | 同一公式中为防包干制（无读秒、无加秒）超时而从基本用时扣除的余量（ms） |
| MinimumThinkingTime | 2000 | 同一公式中的最小思考时间（ms）。剩余时间优先 |
| SlowMover | 100 | 同一公式中最佳时间的倍率（%） |
| RoundUpToFullSecond | true | 在同一公式中将思考时间向上取整至整秒 |
| VisitLeadEarlyStop | false | 在经过常规预算的 1/10 和最小时间后，若首位领先优势大于剩余预估访问次数则提前结束。若仅有唯一合法着法则在最小时间结束 |
| ExtendCloseSearch | false | 第 21 手起，若剩余基本用时超过判定时常规预算的 2 倍，且前 2 候选着法访问次数接近或次席胜率更高，则仅延长一次，最多延长至 2 倍 |
| VisitDistributionInterval | 100 | 根节点每累计多少次已完成访问比较一次访问分布 |
| MinVisitKLGainMicros | 0 | 若相对上次的访问分布 KL 增量平均到每次访问低于设定值的百万分之一，则在达到最小时间后停止。0 表示禁用 |
| PolicyKLTime | false | 将访问分布相对于策略的 KL 值的 4 倍（限制在 0.5〜4 倍）乘在实际耗时校正前的常规预算上。与 UseTimeHistory 同用时，KL 校正带来的增幅也不超过原预算的 4 倍。遵守最小／最大时间与绝对期限，且接近局面延长成立后不再重新校正 |
| CompareConvergingLines | false | 在 VisitLeadEarlyStop 判定中，经过常规预算的 1/8 后，若首位与次席的主要变例在 2 手后或 4 手后合流，则改为与第三位比较 |
| UseTimeHistory | false | 用同一对局中“实际耗时 ÷ 常规预算”的平均值去除下一次的常规预算。校正范围为 0.5〜2 倍，且受最小／最大时间限制。对局开始／结束、着法回退或分支时重置。若 GUI 每手仅发送 `position sfen <当前局面>`，历史会每手重置，校正不会生效 |
| CountBatchDuplicateMisses | false | 启用缓存且 batch 宽度大于等于 2 时，按次搜索汇总同一 batch 内与先前 miss 输入相同的行数，并通过 `info string nn_batch_duplicate_misses` 输出。重复行仍会传入推理 |
| ImmediateCacheHits | false | 在 batch 收集期间，立即展开命中 NN 缓存的叶节点，并将其访问反映到下一次选择中。命中的数量不补充推理行 |
| ImmediateKnownLeaves | false | 在 batch 收集期间，立即反映终局、已确定或达到深度上限的叶节点并继续收集。即时反映数量上限为 1 个 batch 的宽度 |
| BatchTreePercent | 0 | 每次开始收集 batch 时，最多收集至当前树节点数的指定百分比（1〜100%，向下取整，至少 1 行）。0 表示禁用。上限均受 `DNN_Batch_Size` 与评估器容量限制 |
| ReuseSubtree | false | 若包含手数的起始 SFEN 相同且着法序列延续，则继承实际走出分支的访问统计和主要变例 |
| ReuseSubtreeMaxNodes | 0 | 替换为根节点时子树节点数的上限。0 表示不限数量 |
| MovePathSubtreeReuse | false | 当 `ReuseSubtree=true` 时，即使在 `DrawValueMode=Mover` 或子树包含常规重复确定结果的情况下也能复用子树。在串行搜索中，超过半容量的子树也可纳入复用范围 |
| USI_Ponder | false | 接受 `go ponder` 与 `ponderhit`，并在 `bestmove` 中附带主要变例的应手 |
| Stochastic_Ponder | false | ponder 期间回退预计着法，搜索对手行棋的局面 |
| LeafMatePlies | 0 | 在非根未展开局面中，推理前检查的短手数将死上限（0、1、3、5）。0 表示禁用。确认将死的叶节点确定为胜。 |
| LeafDfpnNodesLimit | 0 | 在非根未展开局面中，推理前使用的 df-pn 节点数上限（0〜10000）。0 表示禁用。若同时启用了短手数判定，仅对短手数未发现将死的叶节点进行检查。 |
| RootMateSearch | true | 在专用 CPU 线程上与 MCTS 并行执行根节点的 df-pn。若结合对局历史与手数上限确认了将死，则采用该首着。在 MultiPV 模式下也仅带 `score mate` 显示已证明的 1 条变例，且不适用认输阈值。 |
| RootDfpnNodesLimit | 0 | 根节点 df-pn 的节点数上限。0 表示无节点数上限。 |
| RootDfpnTimeMillis | 300 | 在带计时的搜索中，若 MCTS 先结束，则从 `go` 起最长等待 df-pn 至此时间（ms）。同时受当前行棋时间上限与绝对期限约束。设为 0、显式 `go nodes` 或 `stop` 时不额外等待。别名为 `DfPn_Min_Search_Millisecs`。 |
| DfPn_Hash | 2048 | 根节点 df-pn 使用的置换表大小（1〜4096 MiB）。启用时随专用线程一同分配，并在各手之间复用该区域。 |

根节点和叶节点的 df-pn 会遍历防守方的所有合法应手，在对局历史和终局设置下确认所有分支均将死后才会采用。若无法还原分支或耗尽验证预算，则使用 MCTS 的搜索结果。在根节点采用将死时，会显示经过验证的最长分支。`LeafMatePlies` 同样会对证明将死的所有分支校验对局规则。判定细节与测量方法请参阅 [rshogi-mcts 的 README](../rshogi-mcts/README.zh-CN.md)。

根节点的 df-pn 在 `go ponder` 下也会检查 `position` 指定的局面，并在 `ponderhit` 后继续同一搜索。在随机 ponder 期间，即使找到证明也会继续 MCTS，若 `ponderhit` 命中则采用该证明；若预测未命中则丢弃该证明。证明仅用于当前这一手，返回着法前会先回收已提交的推理。早期版本中 `RootDfpnTimeMillis=0` 用于解除选项设定的时间上限，在带计时搜索中会适用“常规预算与绝对期限较小值的一半减去已耗时”作为上限；现在则表示 MCTS 结束后额外等待时间为 0，MCTS 运行期间 df-pn 仍并行执行。

当 `ReuseSubtree=true` 时，GUI 通过 `position` 发送起始局面及自此之后的全部着法。`go nodes N` 指定本次新增的已完成访问次数上限。`UCT_NodeLimit` 适用于包含继承部分在内的根节点已完成访问次数，对 ponder 和 infinite 同样生效。若仅继承部分就已达到上限，则直接根据该根节点的信息作答。`info nodes` 与 NPS 根据本次新增的已完成访问次数计算，而候选着法比较会包含继承部分。启用 `DebugMessage=true` 时，会显示继承访问次数及各搜索器按丢弃原因分类的累计统计。

复用子树要求包含手数的起始 SFEN、截至上一次的着法序列以及对局／配置世代均一致。引擎沿新增着法定位子树；若发生着法分支、回退或目标分支尚未展开，则新建根节点。在 `DrawValueMode=Root` 下，以及常规重复判定启用了 `TwofoldRepetition=true` 或 `HandRepetitionMode` 时，历史延长的局面会新建根节点。在默认复用方式下，若 `DrawValueMode=Mover` 或子树中存在由常规千日手、连续将军确定的结果，也会新建根节点。

启用 `MovePathSubtreeReuse=true` 后，即使处于 `DrawValueMode=Mover` 或子树中存在常规重复确定的结果，也可以复用。无论哪种方式，将分支替换为新根节点时，若子树节点数超过 `ReuseSubtreeMaxNodes` 的正上限，都会丢弃该子树。常规 ponder 的 `ponderhit` 从同一根节点继续搜索时，不受此上限约束。默认值 0 不对节点数施加额外限制。共享搜索仅在启用了 `ReuseSubtreeMaxNodes` 或 `BatchTreePercent` 时统计节点数。

在共享搜索中，下一次搜索入口会将推进到的分支设为新根节点，继承访问统计与证明，并将其余树体交给释放线程。即使触发超时或 `stop`，也会先确定根节点，仅跳过额外搜索。常规 ponder 的 `ponderhit` 从同一根节点继续；随机 ponder 则将根节点切换至与应手对应的节点。已提交的推理会在搜索汇合前完成回收。

在 `UCT_Threads=1` 下，使用默认复用方式时，若子树的节点数或边数超过各自容量的一半，则新建搜索树进行搜索；当 `MovePathSubtreeReuse=true` 时，直至满容量的子树均属于复用候选。重整在下一次搜索准备阶段执行，若因达到常规预算的一半、最小思考时间、`stop` 或 `ponderhit` 期限中的任一条件而中止重整，则在剩余时间内新建树进行搜索。若因容量不足而停止，则返回已完成部分并丢弃该树。

启用 `HistoryWindowRepetition=true` 后，将包含对局历史在内按由近及远顺序检查前 4、6、…、16 手，一旦发现相同局面或持驹分出优劣的相同棋盘局面即确定结果。相同局面首次再现判为和棋，连续将军方判负，相同棋盘局面下持驹占优判胜、处于劣势判负。对于新的非根叶节点，会优先判定手数上限；若窗口内无匹配项，则继续执行宣言胜或无合法着法等局面判定。重复判定完全在历史窗口内完成，不再执行常规四次相同局面判定、`TwofoldRepetition` 或 `HandRepetitionMode`。短手数将死判定以及根节点／叶节点的 df-pn 证明验证也使用与 MCTS 相同的终局判定。该重复设置及其确定结果不会妨碍子树复用。若因重复而闭合的叶节点在实战中被走出，引擎会以该局面作为根节点重新展开。

根节点专用的 cpuct 与 FPU 系数每次在新根节点选择时都会应用。节点中累计的价值、平方偏差与已选先验概率之和不包含系数，因此可以直接继承。访问分布的 KL 以新根节点各着法的访问次数作为初始基准。时间预算每次重新计算，对局中的实际耗时记录遵循 `UseTimeHistory` 的规则。

`Draw_Ply` 是 `MaxMovesToDraw` 的别名。`setoption` 对两个名称均以相同的范围和单位受理，并以最后一次成功受理的值为准。`usi` 中仅声明代表名称。

当模型文件为 `model.onnx` 时，附带配置文件名为 `model.onnx.ini`。采用 UTF-8 编码（可带 BOM），每行一项，例如 `Softmax_Temperature=174`。空行及以 `#` 开头的行将被忽略。通过 `setoption` 显式指定的设置（含别名）优先。生效的值可通过 `info string 名称=值` 确认。未知名称、值错误（包括与显式指定重复的行）以及在附带文件中指定模型路径或加载开关均会报错，该文件的设置不会被应用。文件不存在或禁用了加载时，将使用显式指定值与引擎默认值。

在 `BestMoveMode=VisitGatedQ` 下，确定胜优先级最高，确定和棋与未确定同列中间档，确定负排在最后。当根节点结果未确定且基准着法为中间档的已访问着法时，在同档候选着法之间进行比较。基准着法为中间档中访问次数最多者，访问次数相同时取 Q 值更高者。Q 为从根节点行棋方视角看到的访问价值平均值（胜 1、负 0），确定和棋则采用与设置对应的和棋价值。

设 d 为候选着法与基准着法的 Q 值之差乘以 2 并裁剪至 0〜1 后的值，则所需访问比例为 `max((1 − d)^指数, 下限)`。仅当候选着法的访问次数严格大于最多访问次数与该比例的乘积时，才切换至 Q 值更高的着法。根节点访问次数少于 100 时默认使用指数 25、下限 0.325；100 次及以上时使用指数 40、下限 0.18。

候选着法的胜率从根节点行棋方视角来看，确定胜为 1.0，确定负为 0.0，其余为已完成访问的平均值。换算为 `score cp` 时，会将胜率限制在 0.001〜0.999 之间。

提前结束与延长仅在尚有剩余基本用时的计时搜索中生效，不适用于指定访问次数、固定时间、无限制搜索及纯读秒模式。指定访问次数同时附带计时参数时也采用固定公式。固定公式的最小时间为 0，当基本用时与读秒并用时，可能会在进入读秒之前提前结束。

绝对期限从搜索开始起算，仅从“剩余基本用时＋读秒”中扣除 `MoveOverhead`。`NetworkDelay` 在按手数分配时间的公式内部扣除。延长后仍受分配公式的最大时间与绝对期限约束。

`Cumulative` 从父节点平均胜率中减去“系数 × 累计先验概率的平方根”，下限为 0。父节点平均胜率的分母通常为已完成访问次数，当 `OutgoingVisitStats=true` 时为已完成访问次数与虚拟访问次数之和。

累计先验概率也会计入同一着法的重复选择。在 batch 收集期间，若因访问预约无法进入子节点而退回一层在父节点重新选择时，也会累加所选着法的先验概率。取消预约后累计值仍保留。立即选择确定胜着法或无候选着法时不累加。

`Visited` 对每条已有已完成访问的边仅计入一次先验概率，并直接使用降低后的值。`FpuReductionMilli` 与 `RootFpuReductionMilli` 以胜率尺度的千分比指定。

搜索系数为 `初始值 + factor × ln(1 + (N + offset) / base)`。其中 N 为包含预约在内的父节点访问次数，启用 AddOne 时 offset 为 1。未启用 `RootHasOwnCpuct` 时，根节点使用与内部节点相同的设置。

标准差校正会将探索项乘以 `1 + scale × (标准差 / 先验值 − 1)`。已完成访问不超过 1 次时倍率为 1。标准差以胜率 0.5 为原点、每次访问权重为 1 计算得出。在串行搜索中，除 `TreeMemoryMB` 的 arena 之外，启用对应功能时每个最大节点槽位还需额外分配 4 字节用于累计 FPU、8 字节用于标准差校正。

支持 `go nodes`、`go movetime`、`go btime/wtime` 与 `binc/winc`、`byoyomi`、`go infinite`、`stop`。思考时间自收到 `go` 时刻起算，包含回收上一次搜索、模型初始化和根节点准备。nodes 为已完成的 MCTS simulation 次数。在 `RootMateSearch=true` 且存在将死的局面下，受 df-pn 与 MCTS 结束先后顺序影响，`go nodes N` 的访问次数或着法可能会变化。depth 为主要变例的长度。串行搜索中的 hashfull 以节点和边 arena 使用率较大者按千分比显示。评估请求次数输出在 `info string evaluations`，实际 backend 调用次数输出在 `nn_calls`，缓存命中次数输出在 `cache_hits`，缓存分配字节数输出在 `cache_bytes`。

当 `DNN_Batch_Size > 1` 时，单个工作线程会预约多个未评估的叶节点并进行 batch 推理（`InferenceSlots=1` 时为同步推理，2 及以上见后文）。
`ImmediateCacheHits`、`ImmediateKnownLeaves` 与 `BatchTreePercent` 仅在 `DNN_Batch_Size` 大于等于 2 时生效。
`ImmediateCacheHits` 还需要 `NNCacheMiB > 0`。缓存命中计入该次收集宽度，而已知叶节点可另行即时反映至相同宽度。两者同时启用时，单次收集最多可即时反映收集宽度 2 倍的叶节点。
首次根节点评估为单局面，此外受访问次数、时间、stop 及同时可选叶节点数的影响，也可能产生较小的 batch。
`DNN_Batch_Size` 为上限值，并非强制每次推理都达到该局面数。访问预约与已完成访问次数分开统计，`go nodes` 及汇报的 nodes 均采用已完成的 simulation 次数。
由于 batch 搜索在评估前的访问预约会改变叶节点选择顺序，因此不保证与相同 nodes 的 scalar 搜索在 bestmove、PV 或 value 上一致，也不保证速度或棋力必然提升。默认值 1 保持 scalar 路径。

当 `OutgoingVisitStats=true` 时，节点的访问次数与胜率之和仅汇总从该节点走棋得到的结果。叶节点的首次评估返回给出发边。根节点的首次评估也不计入 `go nodes`，`info nodes` 显示经过根节点出边的新增已完成访问次数。与 `FpuMode=Cumulative` 组合使用时，FPU 将走棋结果之和除以已完成访问与虚拟访问之和，再按累计先验概率降低；在此组合下，当结果之和为 0 时，FPU 为 0。

当 `DiscardPendingLeafCollisions=true` 时，等待推理的叶节点也纳入选择对象，撞上的尝试会连同整条路径一并丢弃。该路径上的虚拟访问在 batch 推理完成前会一直计入 Q 的分母和探索项。缓存命中与已知叶节点会当场反映，并与冲突一样各自消耗 1 次尝试。例如 `DNN_Batch_Size=128` 时最多尝试 128 次。同时会统计有效预约数以避免超过指定的已完成访问次数。在 `UCT_Threads=1` 下，即使 `InferenceSlots` 大于等于 2，也仅由单线程负责操作搜索树，推理结果按提交顺序写回。

在 batch 收集期间若根节点结果已确定，则会取消尚未提交的推理行。此外，由于 `DrawValueMode=Fixed` 下内部节点的和棋也会被确定，搜索可能会早于 `go nodes` 上限结束。

仅在启用 batch 时，会另行输出一条 `info string` 行，包含 `nn_positions`（送入 backend 的局面数）、`nn_batch_limit`（设定的上限）、`nn_batch_mean`（nn_positions / nn_calls，调用 0 次时为 0）、`mcts_batch_workspace_bytes`（预约、输入、输出缓冲区）及 `cache_batch_workspace_bytes`（cache wrapper 的 batch 缓冲区）。cache hit 次数按局面数计。原有的 `info string nn_calls ... cache_hits ... cache_bytes ...` 行格式不变。

`NNCacheStorage=LegalMoves` 在保持完整输入比对的前提下，将每条缓存压缩为合法着法的 label、乘以温度前的 logit 及 value。在相同的 `NNCacheMiB` 下可容纳更多条目。搜索读取到的数值与 FullPolicy 一致，但由于替换方式（按写入顺序的环形区域）不同，命中次数不会与 FullPolicy 完全一致。

`GpuProvider=DirectML` 需将包含 DirectML 的 Windows 版 ONNX Runtime（`onnxruntime.dll` 与 `DirectML.dll`）路径指定给 `ORT_DYLIB_PATH`。可在非 NVIDIA GPU 上运行。TensorRT、`CudaTF32` 及面向 CUDA 的构建 feature 不生效。DirectML 不支持的算子由 ONNX Runtime 在 CPU 上执行。

`TensorRTCachePerConfiguration=true` 的子目录名根据 `.onnx` 文件内容哈希、CUDA Runtime 报告的 GPU 产品名称、`DNN_Batch_Size`、输入格式、精度设置以及 ONNX Runtime 构建信息哈希生成。更换模型、GPU、`DNN_Batch_Size` 或 ONNX Runtime 时不会误加载旧引擎。由于 TensorRT、CUDA、驱动版本及位于 `.onnx` 外部的权重文件不包含在目录名中，更改这些项目时请更换 `TensorRTCacheDir`。

指定 `TensorRTBatchProfiles` 后，引擎会选择能容纳当前输入行数的最小上限，并使用针对该上限优化的会话对实际行数进行推理。由于每个区间（包括末尾直至最大批次的区间）都会为每个推理槽位创建独立的 TensorRT 会话，模型加载时间与 GPU 内存占用会随“区间数 × `InferenceSlots`”增加。无论 `TensorRTCachePerConfiguration` 取值如何，缓存都会按全部上限组合及各区间分别保存。

在 TensorRT 中使用经 `compact_basic_onnx.py` 转换的 u8 模型时，假定整个计算图均由 TensorRT EP 执行。开头的 Cast/Expand 受 TensorRT 支持。若计算图被切分，导致动态形状的中间张量作为 TensorRT EP 的输入，可能会造成会话构建失败。

`TensorRTTimingCache` 用于缩短第 2 个及以后引擎的构建时间。使用 timing cache 构建的引擎与未使用时在各层实现选择上可能不同，因此输出结果的末位数字不一定完全一致。引擎的保存路径按 timing cache、上下文内存共享与 LayerNorm FP32 的组合分开。请仅放置由可信机器生成的 timing cache 文件。

在 `USI_Ponder=true` 下受理的 `go ponder` 会暂缓计时，待收到 `ponderhit` 后再启动常规时间预算。`stop` 会立即停止搜索并返回着法。启用 `USI_Ponder=true` 时，会将主要变例的第 2 手作为 `bestmove` 的 `ponder` 输出。启用 `Stochastic_Ponder=true` 时，会回退 `position` 的最后一手来搜索对手行棋局面，并在命中时推进该着法；若着法序列为空则退化为常规 ponder。两者默认均为 false。ponder 期间收到 `isready` 会在不中断搜索的情况下返回 `readyok`。搜索对手行棋局面期间不显示途中的主要变例。命中时即使 `ReuseSubtree=false`，也会将预计着法的分支继承到本次搜索中；若希望预测未命中后也继续复用对手行棋的搜索树，请将 `ReuseSubtree=true`。

不支持开局库、`go depth`、`go mate` 及 `go searchmoves`。对于不支持的 go 参数不会静默忽略，而是直接报错。`go infinite` 即使树满或终局也会等待 stop 后才返回 bestmove。常规 go 可能因触及内存上限而提前结束。

在 GUI、现有对战工具或 CSA 客户端中，可作为普通外部 USI 引擎使用。请将 `DNN_Model` 等作为独立 USI 选项指定，无需指定 NNUE 的 EvalFile 或 edition。为了保留局面的着法历史，请传入 `position startpos moves ...` 或起始 SFEN 加 moves。

`isready` 在完成模型加载和一次 warmup 后返回 readyok。不会将内部和棋评估作为 USI 终局通知发送。当根节点存在合法着法时会返回兜底着法，因此请将对局总手数上限和千日手裁定与对局管理端保持一致。

当 `DNN_Batch_Size > 1` 时，除 scalar warmup 外，还会不经缓存去重对指定的最大 batch 执行一次推理，之后才返回 readyok。要求模型的所有 input/output 均支持动态 batch。固定 batch 的模型、最大 batch 推理失败或内存分配失败都会明确报错，不会尝试回退到 CPU、切换精度或缩小 batch size 重试。修改选项会在对运行中的搜索执行 stop / join 后销毁模型、缓存与搜索器，并在下一次 isready / go 时重新构建。搜索期间的 isready 不会重建正在运行的会话。

在 `UCT_Threads=2..8` 下，多个工作线程同时对同一棵树执行选择与展开。当 `WorkerBatches=2` 时，一边将一个 batch 送去推理，一边在另一个 batch 中收集叶节点；当 `WorkerBatches=1` 时，各工作线程直接将 batch 发送到空闲推理槽位，收到完成通知并将结果写回搜索树后再收集下一批叶节点。批次工作区与叶节点将死搜索器会在后续搜索中复用。
等待推理的叶节点上限为 `UCT_Threads × WorkerBatches × DNN_Batch_Size`。等待中的叶节点越多，尚未反映的评估就越多，相同访问次数下的搜索质量可能会下降。
此模式需要 `DNN_Batch_Size > 1` 和 `InferenceSlots=2..8`，且不可与 `CorrectProvenValues=true` 同用。
即使访问次数相同，线程间的处理顺序差异也可能导致着法或评估值不同。
每个节点的出边存放在连续数组中，子节点由与对应边下标相同的子槽位独占拥有。搜索结束后的 `isready`、`usinewgame`、`gameover` 及配置更改会将旧根节点交给释放线程。常规搜索中的 `isready` 会推进复用世代，而 ponder 中的 `isready` 会维持搜索与世代并返回 `readyok`。

共享搜索中的 `TreeMemoryMB` 是现役与待释放的节点、边数组及子所有权槽位合计的安全上限。默认 `0` 取物理内存与可获取的运行环境上限两者较小值的一半；若无法获取则使用 4096 MiB。若下一次分配会超出上限，则停止展开并返回该手已完成的部分。可通过 `info string evaluations` 中的 `shared_memory_limit` 确认是否因上限停止。如需沿用旧版默认值，请显式指定 4096。启用 `DebugMessage=true` 时，会在 `info string tree` 中输出访问次数、树的字节数及待释放信息。

`InferenceSlots` 是全体工作线程共用的并发推理数量上限。实际可并发执行的数量为 `UCT_Threads × WorkerBatches` 与 `InferenceSlots` 中的较小值。
每个槽位使用独立的推理会话。在 `WorkerBatches=1` 且 `InferenceSlots >= UCT_Threads` 时，所有工作线程可同时发起推理。`UCT_Threads=4` 搭配 `InferenceSlots=2` 同样有效，槽位占满时会等待空闲。
`InferenceThreads` 是每个推理会话内部使用的 CPU 线程数。

`InferenceSlots=1` 与以往相同，在搜索线程内同步执行推理。设为 2 或以上时，会为每个槽位创建使用相同模型、配置和设备的推理会话。由于在 `isready` 阶段按顺序完成各会话的创建与 warmup，各会话可共享同一 `TensorRTCacheDir`。会话及输入输出缓冲区的内存占用会随槽位数增加。
与 `DNN_Batch_Size=1` 同时使用会在 `isready` / `go` 时报错。启用 `TensorRTGraph=true` 时，会为每个槽位创建 CUDA Graph 会话，并在 `isready` 的 warmup（数次满额 batch）期间完成 capture。这基于 ONNX Runtime 的 TensorRT EP 在常规执行 1 次后进行 capture 的行为（已在 ONNX Runtime 1.24 上验证）。

在 `UCT_Threads=1` 下，搜索树的更新以及 NN 缓存的查询与写入均由搜索线程执行，推理结果按提交顺序写回。因此，在相同的初始状态、槽位数和固定访问次数下，搜索结果不会因工作线程完成顺序而变化。
因停止或超时等原因结束搜索时，会先回收所有已提交的推理再作答，因此从 `stop` 到 `bestmove` 之间需要等待已提交推理的剩余执行时间。
`info string nn_calls` 与 `nn_positions` 为全部槽位的总计。

`NNCacheMiB` 对所选格式的完整输入进行比对，保存应用合法着法过滤和 temperature 之前的输出。无论 `ReuseSubtree` 如何设置，缓存在同一对局内均会保留，并在 `usinewgame` / `gameover` 及修改选项时销毁。由于在 `isready` 时即分配并初始化指定容量，因此需要相应的常驻内存。上限涵盖 key、输出、metadata 和特征缓冲区，不包含分配器管理区域以及模型、ORT 和搜索树的内存。该机制旨在保持固定访问次数下的结果一致，在限时搜索下已完成访问次数可能会发生变化。

`UCT_Threads=1` 时的 `TreeMemoryMB` 为 node / edge arena 的预算，0 解析为 4096 MiB。每条边占 40 字节，中盘局面下每 1 GiB 大约可容纳 25〜30 万个节点。除此之外，视启用功能而定，用于累计 FPU、标准差、胜负证明及叶节点将死记录的附加数组每个最大节点槽位最多还需约 24 B。
在 Windows 的默认分配器下，保留这些容量时即会产生内存提交量。若在对局工具等场景下同时运行多个引擎，请为每个引擎显式指定 `TreeMemoryMB`。

MCTS 的 batch workspace 与缓存的 batch workspace 分别独立计算，额外叠加在 `TreeMemoryMB` 和 `NNCacheMiB` 预算之外。`mcts_batch_workspace_bytes` 包含全部槽位的叶节点、路径及输入输出缓冲区；串行搜索中还包含随 arena 上限分配的访问预约区域。
共享树搜索将访问预约内置在节点和边中，batch workspace 显示的是各工作线程的批次与搜索工作区之和。
在 `UCT_Threads=1` 下，无论是同步 batch 还是多槽位模式，预约 metadata 都只随添加到树中的节点和边按需初始化。
多槽位模式不单独分配缓存专用的 batch workspace，而是复用各槽位的缓冲区。
即使 `NNCacheMiB=0` 也需要 MCTS 的 batch workspace。默认的 `DNN_Batch_Size=1` 下两者均为 0 B。

`stm-tokens-v1` 模型接收 int64 类型的 `tokens:[B,96]`，并返回相同的 policy2187 / value1。模型将 81 格棋盘与 14 项持驹归一化为行棋方视角，并在末尾附带指示原始先后的 token。输入不包含历史记录，千日手和连续将军等裁定由搜索侧负责。metadata 中必须包含以下 3 项，未知格式、metadata 不一致或 shape/dtype 不匹配都会导致加载报错。

| metadata | 值 |
|---|---|
| rshogi.input_format | stm-tokens-v1 |
| rshogi.policy_format | direction-destination-2187-v1 |
| rshogi.value_format | stm-expected-score-sigmoid-v1 |

value 为行棋方的期望得分（胜 1、和棋 0.5、负 0）。请确保模型训练规则与 `EnteringKingRule` 等设置保持一致。token 格式的模型定义与导出请参阅 [Python 包](../../python/rshogi-dl/README.md)。现有工具的 basic 专用 API 不接受 token 模型。

`TensorRT=true` 需要支持 GPU 的 ONNX Runtime 以及与其 TensorRT execution provider 对应的 NVIDIA TensorRT 库。token 输入与基本格式输入（`input1`、`input2`）的模型均可使用。模型的输入格式会在加载前根据元数据自动判定。请将 `Device` 设为 CUDA device id。TensorRT 未接管的算子会交由 ONNX Runtime 的 CUDA 等后端执行。TensorRT 的 FP16 与常规 CUDA 的推理数值可能存在差异。

首次 `isready` 会针对 1〜`DNN_Batch_Size` 的输入构建 TensorRT 引擎。若在多进程中使用，请先用模型、配置和 GPU 一致的单进程生成缓存。若变更了模型内容（包括同名替换模型）、profile 设置、ONNX Runtime 或 TensorRT 版本或 GPU，请指定新的缓存目录。

`TensorRTGraph=true` 可用于基本格式（float / u8）和 token 格式。需要 `TensorRT=true`、`DNN_Batch_Size > 1` 以及 CUDA 12 runtime（Linux 为 `libcudart.so.12`，Windows 为 `cudart64_12.dll`），且整个模型必须能够完全分配给 TensorRT。引擎会为满额批次分配专用会话与 GPU 缓冲区；补齐后执行宽度（含 `NNMinBatchSize`）仍未满额的批次则交由常规 TensorRT 会话执行。启用 `TensorRTPadToGraph=true` 时，会复制首行局面将批次补满，并仅返回真实局面的输出。增大执行宽度时，同一局面的数值也可能出现差异。由于需要额外的 VRAM，尤其在多个引擎共享同一 GPU 时，请留意速度与内存使用量。

`CudaTF32` 接受 `true` / `false`，变更时会重建模型与缓存。若需严格比对 FP32 输出，请使用 `CudaTF32=false` 和 `TensorRT=false`。由于 runtime 的默认精度可能允许 TF32，即便同为 float32 输入输出，结果也可能与 CPU 存在差异。

处理 `quit` 时会向搜索发出停止指令，并最多等待工作线程 250 ms。
退出流程设有 500 ms 期限，在剩余时间内尝试刷新标准输出与标准错误。
推理会话与搜索树的回收交由操作系统处理。USI 响应按行刷新。
由于 USI 协议无需对 `quit` 作出响应，收到 `quit` 后残留的 `bestmove` 等输出可能会被丢弃。
标准输入遇到 EOF 时会停止并汇合搜索、销毁会话。在 Unix 上，刷新标准输出与标准错误后会调用 `_exit`，以绕过 ORT 的进程级退出清理。
若退出前检测到致命错误，将返回非 0 退出码。

### 行棋开始诊断

启用 `DebugMessage=true` 时，会在正式搜索的 `bestmove` 之前输出一行 `info string turn_start`。其中 `mode` 表示模式：常规搜索为 `go`，常规 ponder 命中／未命中为 `ponder_hit` / `ponder_miss`，随机 ponder 为 `stochastic_hit` / `stochastic_miss`。miss 在停止旧 ponder 并执行下一次 `go` 时输出。仅 ponder 单独结束时不会输出该行。

```text
info string turn_start mode=stochastic_miss ponder_go_us=-50000 ponderhit_us=- stop_us=0 position_us=100 go_us=120 stop_notified_us=90 old_inference_ready_us=410 old_apply_us=455 join_us=500 root_prepare_us=580 root_ready_us=850 first_leaf_us=930 first_submit_us=1000 first_ready_us=1400 root_transition_us=12 inherited_visits=72 go_wait_us=380 go_prepare_us=350 start_to_ready_us=1280 old_inference_wait_us=320 search_stop_us=- inference_status=ok old_inference_status=ok
```

时间均为由单调时钟采集的微秒级相对值。基准时刻：常规搜索为收到 `go`，hit 为收到 `ponderhit`，miss 为收到前序 `stop`；省略 `stop` 的 miss 以收到 `go` 为基准。早于基准的时刻显示为负值，无对应事件的字段显示为 `-`。

| 字段 | 含义 |
| --- | --- |
| `ponder_go_us`、`ponderhit_us`、`stop_us`、`position_us`、`go_us` | 收到对应输入的时刻。`position_us` 仅在伴随旧搜索汇合的行棋时记录 |
| `stop_notified_us`、`old_inference_ready_us`、`old_apply_us`、`join_us` | 向旧搜索发送停止通知、通知后最后一次推理完成、最后一次将结果写回搜索树以及旧搜索线程汇合的时刻 |
| `root_prepare_us`、`root_ready_us` | 开始历史比对与准备搜索树的时刻，以及根节点确定的时刻 |
| `first_leaf_us`、`first_submit_us`、`first_ready_us` | 开始选择首个叶节点、首次提交新推理以及该推理成功的时刻。在同步标量推理中，提交边界为调用评估器前夕（包含评估器内的输入生成）；在槽位模式下为送入通道处理前夕。命中缓存时不会填写推理时刻 |
| `root_transition_us`、`inherited_visits` | 确定共享树根节点并将旧根节点移交释放线程所消耗的时间，以及所确定根节点的继承访问次数 |
| `go_wait_us`、`go_prepare_us` | 收到 `go`（hit 时为 `ponderhit`）时剩余的旧搜索汇合等待时间，以及从收到命令与汇合二者较晚者起至根节点确定的准备时间 |
| `start_to_ready_us` | 从收到 `go`（hit 时为 `ponderhit`）起至首次提交的推理完成为止的时间 |
| `old_inference_wait_us` | 从发送停止通知起至旧搜索最后一次推理完成的时间。若被统计的旧搜索在停止后没有已完成的推理则为 `0` |
| `inference_status`、`old_inference_status` | 分别对应本次搜索与旧搜索：若存在推理提交或执行失败则为 `failed`，全部成功则为 `ok`，未提交推理则为 `-` |
| `search_stop_us` | 结束输出本行的本次搜索的 `stop` 接收时刻 |
