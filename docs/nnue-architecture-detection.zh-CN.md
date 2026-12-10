<!-- i18n-source: 472d2d3a048155ec34c2dbb580ff238009f08897 -->
[日本語](nnue-architecture-detection.md) | [English](nnue-architecture-detection.en.md) | **简体中文** | [繁體中文](nnue-architecture-detection.zh-TW.md)

# NNUE 架构自动检测

模型的接收条件请参阅 [NNUE 支持表](nnue-supported-architectures.zh-CN.md)，
edition 的选择请参阅 [构建指南](build.zh-CN.md)。
加载时会结合文件版本、文件头和 payload 大小进行判定。

## 各 edition 的检测规则

| 模型 | universal edition | 固定 / family edition |
|---|---|---|
| HalfKX（HalfKP / HalfKA 系列） | 若匹配已知的 payload 大小，则优先采用对应的维度；未匹配时则校验并使用文件头中的维度 | 选择与已知 payload 大小匹配的配置，拒绝构建中未包含的配置 |
| LayerStacks | 从文件头读取 FT、维度、扩展和所存储的 bucket 数量，在运行时进行配置 | 将文件头中的配置与构建中包含的 FT、维度和扩展进行核对 |

HalfKX 的特征集和激活函数同样根据文件头判定。
universal 的 Auto 会检查 FT 输入维度；固定 HalfKP 的 reader 不检查该项。
不接受训练用的未合并 `Factorizer` 权重。
通过优先匹配已知文件大小，也能兼容层维度标注不准确的旧版 nnue-pytorch 模型。
不过，这并不会自动修正文件头中的所有错误。

由于 LayerStacks 的 FT 使用 LEB128 压缩，因此不会根据文件大小反推层维度。
`0x7af32f20` 为存储 9 个 bucket 的格式，`0x7af32f21` 为在文件头中记录所存储 bucket 数量的格式。
由于 bucket 的分配方式无法仅凭模型形状确定，因此还需要与训练时相同的 routing 配置。

### HalfKX 与已知大小的匹配

将扣除文件头长度后的大小与各特征集已知的 `L1 / L2 / L3` 进行匹配。
payload 为以下各项之和：

```text
network_payload = FT_bias + FT_weight
                + l1_bias + l1_weight + l2_bias + l2_weight
                + output_bias + output_weight
```

各项大小的单位均为字节。文件头为 `12 + arch_len` 字节，FT 与网络的 hash 共计 8 字节。
匹配已知大小时，不含 hash 的 payload、加上 hash 后的 payload + 8，
以及在此基础上额外加上 1~63 字节 bullet 格式填充的大小，均视为匹配。
universal 会校验末尾是否为重复的 `bullet` 标记；固定 HalfKP 的 reader 不检查末尾。

对于未知大小，universal 会根据文件头中的维度计算所需字节数，并拒绝 payload 不足或末尾异常的文件。
在固定 / family edition 中，若不匹配任何已知大小，则会返回 `Unknown architecture` 以及与候选配置的差值。
支持的维度列表汇总在 [NNUE 支持表](nnue-supported-architectures.zh-CN.md#halfkp--halfka-系列) 中。

## 显式修正特征集

通过 USI 的 `NNUE_ARCHITECTURE` 显式指定特征集时，universal 和固定 edition 均会
采用指定的特征集。这样可以修正写错的特征集名称或 FT 输入维度，但
payload 的形状和长度仍需与所选特征集相符。
该设置并非用于随意替换激活函数、层维度或其他 metadata。

通常请使用 `Auto`。无法通过 override 强制读取其他布局或被截断的文件。
LayerStacks 专用的 `0x7af32f21` 无法作为 HalfKX 加载。

## 评估值的 scale

HalfKP 的 `fv_scale` metadata 仅采用 1~128 的整数。
当其为 0、负数、大于 128、格式无效或缺少 metadata 时，将使用默认值 24，不会仅因此导致加载错误。

USI 的 `FV_SCALE=0` 表示使用模型的 metadata 或默认值。
显式指定的正值优先于 metadata。模型 metadata 的允许范围与 USI override 的约定彼此独立。
`FV_SCALE` 仅用于评估值的换算，不会转换权重的量化格式。

## 无法加载时

1. 确认所使用的 edition 是否与模型的特征集、维度、激活函数及扩展相匹配。
2. 如果文件头存在误写，请先核实发布来源标明的特征集，再指定 `NNUE_ARCHITECTURE`。
3. 如果出现 `Unknown architecture` 或 payload 不足，请检查格式是否不符，或传输过程中是否出现残缺。
4. LayerStacks 的 routing 错误请按照 [支持表中的配置步骤](nnue-supported-architectures.zh-CN.md#分桶方式的设置) 处理。

## 相关实现位置

- `crates/rshogi-core/src/nnue/network.rs`: 加载入口与按 edition 的分发
- `crates/rshogi-core/src/nnue/spec.rs`: 文件头解析、通过 `network_payload_halfkp` /
  `network_payload_halfka_hm` / `network_payload_halfka` 计算大小，以及
  通过 `detect_architecture_from_size` 与已知大小进行匹配
- `crates/rshogi-core/src/nnue/dynamic_halfkx.rs`: universal 的 HalfKX reader
- `crates/rshogi-core/src/nnue/dynamic_layer_stacks.rs`: universal 的 LayerStacks reader

## 参考

- [AobaNNUE](https://github.com/yssaya/AobaNNUE): HalfKP 768×2-16-64 的发布来源
- [bullet-shogi](https://github.com/SH11235/bullet-shogi): NNUE 训练器
