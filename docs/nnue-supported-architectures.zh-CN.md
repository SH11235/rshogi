<!-- i18n-source: d9c8b64a89ec8e25ebc588133a3957aad0a3296d -->
[日本語](nnue-supported-architectures.md) | [English](nnue-supported-architectures.en.md) | **简体中文** | [繁體中文](nnue-supported-architectures.zh-TW.md)

# 支持的 NNUE 架构

请使用与模型格式和形状相匹配的引擎。如需使用多种格式，请选择默认的 `edition-universal`；若使用固定 edition，请选择与模型一致的配置。构建方法和 edition 列表请参阅[构建指南](build.zh-CN.md)。

模型通过 `EvalFile` 指定，`FV_SCALE` 请按发布方的推荐值设置。使用 LayerStacks 时，还请在 `isready` 之前设置下文所述的分桶方式。

## edition 的选择与加载条件

此处的“支持”是指已实现 reader 和评估路径，并不保证所有已训练模型与 ISA 组合的推理结果一致。请一并确认发布模型的特征、量化格式、形状、扩展和 routing。

形状中的 `L1×L2×L3` 是 rshogi 的记法，分别表示 FT 输出宽度、第一个全连接层输出宽度和下一个全连接层输出宽度。它对应 tatara 的 `ft_out / l1_out / l2_out`，最终输出宽度为 1。例如，tatara 的 `l2_out=64` 即对应本表中的 `L3=64`。

| 项目 | `edition-universal` | 固定 edition / family edition |
|----|---------------------|-------------------------------|
| HalfKX 的 FT | HalfKP、HalfKaSplit、HalfKaMerged、HalfKaHmSplit、HalfKaHmMerged | 仅限构建中包含的 FT |
| LayerStacks 的 FT | 上述 5 种，以及 HalfKaHmMerged 的 EffectBucket | 需在构建中包含 FT 和 EffectBucket 设置 |
| HalfKX 的形状 | 各宽度为 1~16384。PairwiseCReLU 的 L1 须为偶数。要求头部与 payload 一致 | 下文所述静态配置与构建的组合 |
| LayerStacks 的形状 | L1 为正偶数，L2 为 2 及以上，L3 为 1 及以上。各宽度不超过 16384 | 构建时从下文所述 11 种配置中选择 |
| LayerStacks-DenseConcat | 不支持 | 专用 edition。HalfKaHmMerged 的 FT 宽度为 768 / 1024 / 1536 / 2304 / 4096 / 6144 / 8192 / 12288，HalfKaMerged 的 FT 宽度为 1024 / 1536（preset 仅限 Threat 512）。两者的后段均为 16-64 |
| HalfKX 的激活函数 | CReLU / SCReLU / PairwiseCReLU | 仅限构建中包含的激活函数 |
| LayerStacks 的激活 | 包含 Product Pooling、SCReLU 与 CReLU 混合以及 skip 的专用结构 | 相同的专用结构。不支持任意激活图 |
| PSQT | 从 LayerStacks 的头部读取 | 包含 `nnue-psqt` 的配置 |
| ThreatProfile | 仅限 profile 0 | 包含与模型相同 profile 的配置 |
| ThreatWidth | 与 FT 相同的全宽度 | 全宽度，或下文所述部分宽度 |
| EffectBucket | 从头部选择 2×2 / 3×3、kingfixed / kingbucketed | 需要 `nnue-effect-bucket` 及对应设置 |
| factorized | 不支持训练用的未合并权重，请导出为 coalesced 推理格式 | 同左 |

尺寸上限并非对内存占用的保证。权重体积会随 FT 的输入维度与输出宽度、Threat、EffectBucket 等增大；乘积 overflow 或 payload 不足等在加载时可检测到的不一致会报错。内存不足时，根据执行路径的不同，进程可能终止，请准备充足的内存。即使固定 edition 具备所需的 FT、尺寸和扩展，也不会对不同的权重布局或量化格式进行转换。并非所有 FT、尺寸和扩展的组合都提供了命名 preset。请在[构建指南](build.zh-CN.md)中确认可用的 preset，其余组合请搭配对应的 atomic feature。使用 family edition 时，有时也需要额外添加扩展。

### 格式与量化

- HalfKX 使用对应的 classic NNUE 头部和整数 payload。FT 的权重与 bias 为 i16，全连接层的权重为 i8、bias 为 i32。
- LayerStacks 使用 `0x7af32f20`（存储 9 个桶）或 `0x7af32f21`（显式指定存储数量，1~16 个桶）。普通 FT 为经 LEB128 压缩的 i16，全连接层为 i8 权重与 i32 bias，PSQT 为 i32，Threat 权重为 i8。
- LayerStacks（含 DenseConcat）会根据头部的 `qa=127` 或 `qa=255` 对 FT 进行变换；未指定 `qa=` 时默认使用 127。将棋子与 Threat 的 accumulator 相加后的因子截断到 0 至 QA 范围内，再将成对乘积分别右移 7 位或 9 位。后段量化采用 QB=64。请将 float checkpoint 导出为推理用的量化格式。`FV_SCALE` 仅用于最终评估值的换算，不会转换权重的量化格式。

### ThreatProfile 与无法使用的模型

使用 universal 加载非零 ThreatProfile 时，会出现 `Threat dimensions mismatch: model=…, runtime=…` 加载错误；对于维度数相同的 profile 4 和 5，则会出现 `runtime threat profiles other than profile 0 are not yet supported` 加载错误。请勿删除 profile 强行加载，而应改用对应的固定配置。

| profile | 需添加到固定配置的 feature |
|---------|---------------------------|
| 0（全部配对） | `nnue-threat` |
| 1 | `nnue-threat,threat-profile-same-class` |
| 2 | `nnue-threat,threat-profile-same-class-major-pawn` |
| 3 | `nnue-threat,threat-profile-step-attacker` |
| 4 | `nnue-threat,threat-profile-full-symdedup` |
| 5 | `nnue-threat,threat-profile-center-symdedup` |
| 6 | `nnue-threat,threat-profile-compact-symdedup` |
| 7 | `nnue-threat,threat-profile-compact-direct` |
| 10 | `nnue-threat,threat-profile-cross-side` |

固定配置同样须保持 FT 与尺寸一致。profile feature 仅选择与模型匹配的那 1 个。profile 0、4 和 5 即使维度数相同，其特征含义也不同，因此互不兼容。未合并的 `Factorizer`、未知 FT、尺寸不匹配以及超出范围的桶数均会作为加载错误处理，请重新导出为推理格式或重新选择适配的 edition。

### ISA 与验证范围

模型文件格式在不同 ISA 间通用，但请确保二进制文件与运行环境相匹配。

| 运行环境 | load / evaluate 条件 |
|----------|------------------------|
| x86-64 scalar / SSSE3 / AVX2 等 | CPU 须支持构建所要求的指令集。可接受的模型条件与上表相同 |
| AArch64 | 须面向对应的 target 构建。可接受的模型条件与上表相同 |
| WASM scalar / SIMD128 | 须面向 scalar 或支持 SIMD128 的环境构建。无论 universal 还是 fixed，模型条件均与上表相同 |

是否启用 SIMD 都不会让原本不支持的 ThreatProfile 或模型格式获得支持。各 target 的构建方法请参阅[构建指南](build.zh-CN.md)。本支持表并非针对所有 ISA 的实际模型一致性测试列表。

与 tatara 对照验证时，还需注意参考评估器 `eval_sfen` 所处理的 FT 和扩展。以 HalfKaHmMerged 为基准的评估器无法证明其他 FT 的一致性。不累加 PSQT 的参考路径需将带 PSQT 的模型排除在比较对象之外。在进度方式中，请统一存储桶数、实际 routing 数量、系数与 `FV_SCALE`，并保持评估值单位一致。rshogi 的 [`eval_sfens`](../crates/tools/docs/eval_sfens.md) 中 `score_cp` 是按步兵=100 换算的值，因此与 tatara 的输出对比时请使用 `score`。

## HalfKP / HalfKA 系列

以下为固定配置中 L1 与 L2×L3 的组合。universal 的宽度限制请参阅上表。请确认模型发布方注明的特征、形状和激活函数。

| L1 | HalfKP | HalfKA_hm | HalfKA |
|----|--------|-----------|--------|
| 256 | 32×32 | 32×32 | 32×32 |
| 512 | 8×64、8×96、32×32 | 8×64、8×96、32×32 | 8×64、8×96、32×32 |
| 768 | 16×64 | 16×64 | 16×64 |
| 1024 | 8×32、8×64 | 8×32、8×64、8×96 | 8×32、8×64、8×96 |

HalfKP 是水匠、tanuki、AobaNNUE 等使用的 classic NNUE 格式。HalfKA_hm 为 Half-Mirror 格式，HalfKA 为 Non-mirror 格式。对于 bullet-shogi 或 nnue-pytorch 的模型，也请不要仅凭生成软件名称判断，务必确认其格式与形状。

激活函数支持 CReLU、SCReLU 和 PairwiseCReLU。由于加载时会进行检测，请确保与所使用的模型一致。检测详情请参阅[架构自动检测](nnue-architecture-detection.zh-CN.md)。

## LayerStacks

`edition-universal` 会从模型中读取形状。在固定配置中，build 名称中间的数字为 `fc_0` 输出尺寸（L2）减去 1 个 shortcut 后的值。对应的 edition 请在[构建指南](build.zh-CN.md)中确认。

| L1 | 全连接层输出尺寸（L2×L3） | build 名称中的尺寸 |
|----|--------------------------------|------------------|
| 512 | 16×32 | `512x15x32` |
| 768 | 8×32、16×32 | `768x7x32`、`768x15x32` |
| 1024 | 16×32、16×64 | `1024x15x32`、`1024x15x64` |
| 1536 | 16×32、32×32、16×64 | `1536x15x32`、`1536x31x32`、`1536x15x64` |
| 2304 | 16×64 | `2304x15x64` |
| 3072 | 16×32、16×64 | `3072x15x32`、`3072x15x64` |

部分宽度的 Threat 由固定 edition 处理。`ThreatWidth=256` 选择 `1536x15x64` 的 `threat256`，`ThreatWidth=512` 选择 `1024x15x64` / `1536x15x32` / `1536x15x64` / `2304x15x64` 的 `threat512`，`ThreatWidth=768` 选择 `1024x15x64` / `1536x15x64` / `2304x15x64` 的 `threat768`。在 DenseConcat 中，`ThreatWidth=3072` 选择 6144-16-64 的 `threat3072`，`ThreatWidth=2816` 选择 8192-16-64 的 `threat2816`。头部省略 `ThreatWidth` 时，表示与 FT 相同的全宽度。

LayerStacks 2304-15-64（SplitSkip）会将 `fc_0` 的 1 个输出专用于 skip，对其余 15 个输出进行激活。该结构的头部中没有 `Head=`。

### LayerStacks-DenseConcat

针对带有 `Head=DenseConcat,` 的模型，提供 768-16-64 / 1024-16-64 / 1536-16-64 / 2304-16-64 / 4096-16-64 / 6144-16-64 / 8192-16-64 / 12288-16-64 的固定配置。这些数字依次表示 FT 宽度、`fc_0` 输出数和 `fc_1` 输出数。对 `fc_0` 和 `fc_1` 的全部输出应用 SCReLU 和 CReLU，并将两层的激活结果拼接为 160 个元素传入 `fc_2`。`fc_0` 末尾 2 个元素之差作为 skip。

请选择与模型的 FT 类型、FT 宽度、Threat 宽度和 ThreatProfile ID 相匹配的 [DenseConcat 专用 edition](build.zh-CN.md#layerstacks-denseconcat)。4096 及以上的 FT 宽度仅适用于 DenseConcat。带 Threat 模型的 `Features=` 输入维度为棋子特征的 73,305 (HalfKaHmMerged) / 131,949 (HalfKaMerged) 加上 `Threat=` 的维度数。不支持针对 DenseConcat 权重的 SPSA、prepacked 格式、EffectBucket 以及向 YaneuraOu 格式的转换。

### 分桶方式的设置

头部包含 `ls_bucket=` 的模型会按其指定选择桶，此时请将 `LS_BUCKET_MODE`、`LS_PROGRESS_BUCKETS`、`LS_PROGRESS_COEFF` 保持未指定状态。头部不含 `ls_bucket=` 的模型，请指定与训练时相同的 `LS_BUCKET_MODE`。

| 模型方式 | `LS_BUCKET_MODE` | 附加设置 |
|--------------|-----------------|----------|
| KingRank9 / SFNN k3k3 | `kingrank9` | 无。使用 9 桶模型 |
| tatara 模型的浮点进度方式 | `progresskpabs` | `LS_PROGRESS_BUCKETS` 与 `LS_PROGRESS_COEFF` |
| 读取系数文件（`f64` LE）并量化为 Q16 计算进度的方式 | `progresskpabsq16` | `LS_PROGRESS_BUCKETS` 与 `LS_PROGRESS_COEFF` |

- `LS_PROGRESS_BUCKETS` 用于指定训练时的桶数，范围为 1~16，且不能超过模型的存储桶数。
- `LS_PROGRESS_COEFF` 用于指定训练该模型时使用的进度系数文件。桶数为 1 时无需设置。
- 使用 `kingrank9` 时，请将 `LS_PROGRESS_BUCKETS` 设为 0（未指定），并将 `LS_PROGRESS_COEFF` 保持未指定状态。
- `progresskpabs` 与 `progresskpabsq16` 的计算结果不同，即使使用相同的系数文件也请勿混用替代。
- 请根据训练所用工具和模型方式选择 `LS_BUCKET_MODE`。`progresskpabsq16` 会将 Q16 系数之和与各桶数对应的 logit 阈值进行比较。与先量化为 256 级再分桶的 BulletOu 格式相比，仅在桶数为 1、2、4、8、16 时分桶结果一致，其他情况（如 3 等）与训练侧不一致。
- 不支持将 k3k3 与进度相结合的方式。

对 SFNN 分桶方式的支持与文件格式兼容性是两回事。YaneuraOu SFNN 格式的文件需先转换为 rshogi 可读取的格式，转换请使用 tatara 的 [`net_from_yo`](https://github.com/SH11235/tatara/blob/main/docs/net-from-yaneuraou.md)。tools 的 native 评估路径同样支持这 3 种方式，适用范围与使用方法请参阅 [tools 的 LayerStacks routing 支持](../crates/tools/docs/nnue-routing.md)。
