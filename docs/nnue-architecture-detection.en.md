<!-- i18n-source: 472d2d3a048155ec34c2dbb580ff238009f08897 -->
[日本語](nnue-architecture-detection.md) | **English** | [简体中文](nnue-architecture-detection.zh-CN.md) | [繁體中文](nnue-architecture-detection.zh-TW.md)

# NNUE Architecture Auto-Detection

For model acceptance criteria, see the [NNUE Support Table](nnue-supported-architectures.en.md);
for selecting an edition, see the [Build Guide](build.en.md).
Loading is determined by combining the file version, header, and payload size.

## Detection Rules by Edition

| Model | universal edition | Fixed / family edition |
|---|---|---|
| HalfKX (HalfKP / HalfKA family) | If it matches a known payload size, prefer those dimensions; otherwise validate and use the header dimensions | Select the configuration matching a known payload size, and reject configurations not included in the build |
| LayerStacks | Read FT, dimensions, extensions, and stored bucket count from the header and configure at runtime | Match the header configuration against the FT, dimensions, and extensions included in the build |

The HalfKX feature set and activation function are also determined from the header.
In universal Auto mode, the FT input dimensions are checked. The fixed HalfKP reader does not check this entry.
Unmerged `Factorizer` weights used for training are not accepted.
Prioritizing known file sizes also supports older nnue-pytorch models whose layer dimension strings are inaccurate.
However, this does not automatically fix all header errors.

Because the LayerStacks FT is LEB128-compressed, layer dimensions are not inferred from the file size.
`0x7af32f20` stores 9 buckets, while `0x7af32f21` specifies the stored bucket count in the header.
Because the bucket routing scheme is not determined solely by the model shape, the same routing configuration used during training is also required.

### Matching Against Known HalfKX Sizes

The file size excluding the header length is matched against known `L1 / L2 / L3` dimensions for each feature set.
The payload is the sum of the following:

```text
network_payload = FT_bias + FT_weight
                + l1_bias + l1_weight + l2_bias + l2_weight
                + output_bias + output_weight
```

Each size is in bytes. The header is `12 + arch_len` bytes, and the FT and network hashes total 8 bytes.
When matching known sizes, a match is accepted for the payload without hashes, payload + 8 with hashes included,
or those sizes plus 1–63 bytes of bullet-format padding.
The universal reader checks whether the trailing bytes consist of repeated `bullet` markers. The fixed HalfKP reader does not inspect the trailing bytes.

For unknown sizes, universal computes the required byte count from the header dimensions and rejects insufficient payloads or invalid trailing bytes.
In fixed and family editions, if no known size matches, `Unknown architecture` is returned along with the differences from candidate sizes.
A list of supported dimensions is summarized in the [NNUE Support Table](nnue-supported-architectures.en.md#halfkp--halfka-family).

## Explicit Feature Set Override

When you explicitly specify a feature set via the USI `NNUE_ARCHITECTURE` option, both universal and fixed editions
use the specified feature set. This can correct a miswritten feature name or FT input dimension,
but the payload shape and length must still conform to the selected feature set.
This option does not arbitrarily replace the activation function, layer dimensions, or other metadata.

Normally, use `Auto`. You cannot use an override to load a different layout or a truncated file.
The LayerStacks-only `0x7af32f21` format cannot be loaded as HalfKX.

## Evaluation Score Scale

For HalfKP `fv_scale` metadata, only integers from 1 to 128 are accepted.
If the value is 0, negative, greater than 128, malformed, or absent, the default value of 24 is used, and this alone does not cause a load error.

USI `FV_SCALE=0` uses the model metadata or the default value.
An explicit positive value takes precedence over the metadata. The allowed range for model metadata and the contract for the USI override are separate.
`FV_SCALE` is a scaling conversion for the evaluation score and does not convert the weight quantization format.

## Troubleshooting Load Failures

1. Check that the edition matches the model's feature set, dimensions, activation, and extensions.
2. If the header is miswritten, verify the feature set documented by the distributor before specifying `NNUE_ARCHITECTURE`.
3. For `Unknown architecture` or insufficient payload errors, check for format mismatches or truncation during transfer.
4. For LayerStacks routing errors, follow the [configuration steps in the support table](nnue-supported-architectures.en.md#configuring-the-routing-mode).

## Implementation References

- `crates/rshogi-core/src/nnue/network.rs`: Loading entry point and per-edition dispatch
- `crates/rshogi-core/src/nnue/spec.rs`: Header parsing, size calculation via `network_payload_halfkp` /
  `network_payload_halfka_hm` / `network_payload_halfka`, and
  matching against known sizes via `detect_architecture_from_size`
- `crates/rshogi-core/src/nnue/dynamic_halfkx.rs`: universal HalfKX reader
- `crates/rshogi-core/src/nnue/dynamic_layer_stacks.rs`: universal LayerStacks reader

## References

- [AobaNNUE](https://github.com/yssaya/AobaNNUE): Distribution source for HalfKP 768×2-16-64
- [bullet-shogi](https://github.com/SH11235/bullet-shogi): NNUE trainer
