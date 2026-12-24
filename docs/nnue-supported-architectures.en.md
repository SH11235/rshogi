<!-- i18n-source: d9c8b64a89ec8e25ebc588133a3957aad0a3296d -->
[日本語](nnue-supported-architectures.md) | **English** | [简体中文](nnue-supported-architectures.zh-CN.md) | [繁體中文](nnue-supported-architectures.zh-TW.md)

# Supported NNUE Architectures

Use an engine that matches the model's format and shape. Choose the default `edition-universal` when using multiple formats, or a configuration matching the model when using a fixed edition. See the [Build Guide](build.en.md) for build instructions and the list of editions.

Specify the model with `EvalFile` and set `FV_SCALE` to the value recommended by the distributor. For LayerStacks, also configure the routing mode described below before `isready`.

## edition Selection and Loading Conditions

Here, "supported" means that the reader and evaluation path are implemented. It does not guarantee identical inference results across all combinations of trained models and ISAs. Check the distributed model's features, quantization format, shape, extensions, and routing together.

The shape `L1×L2×L3` is rshogi's notation representing the FT output width, the first fully connected layer output width, and the next fully connected layer output width. These correspond to tatara's `ft_out / l1_out / l2_out`, with a final output width of 1. For example, tatara's `l2_out=64` corresponds to `L3=64` in this table.

| Aspect | `edition-universal` | Fixed edition / family edition |
|----|---------------------|-------------------------------|
| HalfKX FT | HalfKP, HalfKaSplit, HalfKaMerged, HalfKaHmSplit, HalfKaHmMerged | Only the FT included in the build |
| LayerStacks FT | The 5 types above, plus EffectBucket for HalfKaHmMerged | Include the FT and EffectBucket settings in the build |
| HalfKX shape | Each width 1-16384. L1 must be even for PairwiseCReLU. Header and payload must be consistent | Combination of the static configurations below and the build |
| LayerStacks shape | L1 is a positive even integer, L2 is at least 2, L3 is at least 1. Each width is at most 16384 | Select at build time from the 11 configurations below |
| LayerStacks-DenseConcat | Not supported | Dedicated editions. HalfKaHmMerged: FT width 768 / 1024 / 1536 / 2304 / 4096 / 6144 / 8192 / 12288. HalfKaMerged: FT width 1024 / 1536 (presets for Threat 512 only). Subsequent layers are 16-64 for both |
| HalfKX activation | CReLU / SCReLU / PairwiseCReLU | Only the activation included in the build |
| LayerStacks activation | Dedicated structure with Product Pooling, mixed SCReLU and CReLU, and skip | Same dedicated structure. Arbitrary activation graphs are not supported |
| PSQT | Loaded from the LayerStacks header | Configuration including `nnue-psqt` |
| ThreatProfile | profile 0 only | Configuration including the same profile as the model |
| ThreatWidth | Full width matching the FT | Full width, or the partial widths below |
| EffectBucket | 2×2 / 3×3, kingfixed / kingbucketed selected from the header | Requires `nnue-effect-bucket` and the corresponding configuration |
| factorized | Uncoalesced training weights are not supported. Export to coalesced inference format | Same as left |

The dimension limits are not a guarantee of memory usage. Weight size increases depending on the FT input dimensions and output width, Threat, EffectBucket, and other factors, and inconsistencies detectable at load time—such as multiplication overflow or insufficient payload—result in an error. Out-of-memory conditions may terminate the process depending on the execution path, so prepare sufficient memory. Even if a fixed edition has the required FT, size, and extensions, it does not convert between different weight layouts or quantization formats. Not every combination of FT, size, and extensions has a named preset. Check the presets in the [Build Guide](build.en.md), and for anything else, combine the corresponding atomic features. You may also need to add extensions to a family edition.

### Format and Quantization

- HalfKX uses the corresponding classic NNUE header and an integer payload.
  FT weights and biases are i16, fully connected layer weights are i8, and biases are i32.
- LayerStacks uses `0x7af32f20` (9 stored buckets) or `0x7af32f21`
  (explicit stored count, 1-16 buckets). Standard FT weights and biases are LEB128-compressed i16,
  fully connected layers use i8 weights and i32 biases, PSQT uses i32, and Threat weights use i8.
- LayerStacks (including DenseConcat) converts the FT according to `qa=127` or `qa=255` in the header.
  If `qa=` is absent, 127 is used. The summed piece and Threat accumulator factors are clamped between 0 and QA,
  and the pairwise products are right-shifted by 7 or 9 bits, respectively. Subsequent layer quantization uses QB=64.
  Export float checkpoints to the quantized inference format.
  `FV_SCALE` scales the final evaluation score and does not convert the weight quantization format.

### ThreatProfile and Unsupported Models

Loading a non-zero ThreatProfile with universal produces a load error:
`Threat dimensions mismatch: model=…, runtime=…`, or for profiles 4 and 5 (which have the same number of dimensions),
`runtime threat profiles other than profile 0 are not yet supported`.
Do not strip the profile to force loading; use the corresponding fixed configuration instead.

| profile | feature to add to a fixed configuration |
|---------|---------------------------|
| 0 (all pairs) | `nnue-threat` |
| 1 | `nnue-threat,threat-profile-same-class` |
| 2 | `nnue-threat,threat-profile-same-class-major-pawn` |
| 3 | `nnue-threat,threat-profile-step-attacker` |
| 4 | `nnue-threat,threat-profile-full-symdedup` |
| 5 | `nnue-threat,threat-profile-center-symdedup` |
| 6 | `nnue-threat,threat-profile-compact-symdedup` |
| 7 | `nnue-threat,threat-profile-compact-direct` |
| 10 | `nnue-threat,threat-profile-cross-side` |

Match the FT and dimensions in the fixed configuration as well. Select only the single profile feature
that matches the model. Although profiles 0, 4 and 5 have the same number of dimensions, their features have different meanings and are not compatible.
Uncoalesced `Factorizer` weights, unknown FTs, size mismatches, and out-of-range bucket counts are treated as load errors;
re-export for inference or choose a compatible edition.

### ISA and Verification Scope

The model file format is common across ISAs, but match the binary to your execution environment.

| Execution environment | Conditions for load / evaluate |
|----------|------------------------|
| x86-64 scalar / SSSE3 / AVX2, etc. | The CPU must support the instruction set required by the build. Model acceptance conditions are the same as in the table above |
| AArch64 | Build for a supported target. Model acceptance conditions are the same as in the table above |
| WASM scalar / SIMD128 | Build for a scalar or SIMD128-capable environment. Model conditions for both universal and fixed are the same as in the table above |

The presence or absence of SIMD does not make an unsupported ThreatProfile or model format supported.
See the [Build Guide](build.en.md) for how to build each target.
This support table is not a list of actual-model equivalence tests across all ISAs.

When cross-checking against tatara, also pay attention to the FT and extensions handled by the reference evaluator `eval_sfen`.
An evaluator based on HalfKaHmMerged cannot prove equivalence for other FTs.
Exclude models with PSQT when comparing against a reference path that does not add PSQT.
For progress-based routing, match the stored bucket count, actual routing count, coefficients, and `FV_SCALE`,
and ensure the evaluation score units match as well. Because `score_cp` in rshogi's [`eval_sfens`](../crates/tools/docs/eval_sfens.md) is scaled to pawn=100,
use `score` when comparing against tatara's output.

## HalfKP / HalfKA Family

Below are the combinations of L1 and L2×L3 for fixed configurations. See the table above for universal width constraints.
Check the features, shape, and activation function specified by the model distributor.

| L1 | HalfKP | HalfKA_hm | HalfKA |
|----|--------|-----------|--------|
| 256 | 32×32 | 32×32 | 32×32 |
| 512 | 8×64, 8×96, 32×32 | 8×64, 8×96, 32×32 | 8×64, 8×96, 32×32 |
| 768 | 16×64 | 16×64 | 16×64 |
| 1024 | 8×32, 8×64 | 8×32, 8×64, 8×96 | 8×32, 8×64, 8×96 |

HalfKP is the classic NNUE format used by Suisho, tanuki, AobaNNUE, and others.
HalfKA_hm is the Half-Mirror format, and HalfKA is the Non-mirror format.
For models from bullet-shogi or nnue-pytorch as well, verify the format and shape rather than relying only on the generator name.

Supported activation functions are CReLU, SCReLU, and PairwiseCReLU.
Because they are detected at load time, match them to the model you use.
See [Automatic Architecture Detection](nnue-architecture-detection.en.md) for details on detection.

## LayerStacks

`edition-universal` reads the shape from the model.
In fixed configurations, the middle number in the build name is the `fc_0` output size (L2) minus 1 for the shortcut.
Check the corresponding editions in the [Build Guide](build.en.md).

| L1 | Fully connected layer output size (L2×L3) | Size in build name |
|----|--------------------------------|------------------|
| 512 | 16×32 | `512x15x32` |
| 768 | 8×32, 16×32 | `768x7x32`, `768x15x32` |
| 1024 | 16×32, 16×64 | `1024x15x32`, `1024x15x64` |
| 1536 | 16×32, 32×32, 16×64 | `1536x15x32`, `1536x31x32`, `1536x15x64` |
| 2304 | 16×64 | `2304x15x64` |
| 3072 | 16×32, 16×64 | `3072x15x32`, `3072x15x64` |

Partial-width Threat is handled by fixed editions. For `ThreatWidth=256`, choose `threat256` on `1536x15x64`.
For `ThreatWidth=512`, choose `threat512` on `1024x15x64` / `1536x15x32` /
`1536x15x64` / `2304x15x64`; for `ThreatWidth=768`, choose `threat768` on `1024x15x64` / `1536x15x64` / `2304x15x64`.
For DenseConcat, `ThreatWidth=3072` selects `threat3072` on 6144-16-64,
and `ThreatWidth=2816` selects `threat2816` on 8192-16-64. A header omitting `ThreatWidth` indicates the full width matching the FT.

LayerStacks 2304-15-64 (SplitSkip) reserves 1 output of `fc_0` exclusively for the skip connection and applies activation to the remaining 15 outputs.
Headers for this structure do not include `Head=`.

### LayerStacks-DenseConcat

Fixed configurations 768-16-64 / 1024-16-64 / 1536-16-64 / 2304-16-64 / 4096-16-64 / 6144-16-64 /
8192-16-64 / 12288-16-64 are available for models with `Head=DenseConcat,`. The numbers represent the FT width, `fc_0` output count,
and `fc_1` output count. Both SCReLU and CReLU are applied to all outputs of `fc_0` and `fc_1`,
and the 160 concatenated activation elements from both layers are passed to `fc_2`. The difference between the last 2 elements of `fc_0` serves as the skip connection.

Choose a [dedicated DenseConcat edition](build.en.md#layerstacks-denseconcat) that matches the model's FT type, FT width, Threat width and ThreatProfile ID.
FT widths of 4096 and above are exclusive to DenseConcat. For models with Threat, the input dimension in `Features=` is 73,305 (HalfKaHmMerged) / 131,949 (HalfKaMerged) (piece features) plus
the dimension count in `Threat=`.
SPSA targeting DenseConcat weights, prepacked format, EffectBucket, and conversion to YaneuraOu format are not supported.

### Configuring the Routing Mode

For models with `ls_bucket=` in the header, the bucket is selected according to that specification.
Leave `LS_BUCKET_MODE`, `LS_PROGRESS_BUCKETS`, and `LS_PROGRESS_COEFF` unset.
For models without `ls_bucket=`, specify the same `LS_BUCKET_MODE` used during training.

| Model mode | `LS_BUCKET_MODE` | Additional settings |
|--------------|-----------------|----------|
| KingRank9 / SFNN k3k3 | `kingrank9` | None. Use a 9-bucket model |
| tatara model floating-point progress mode | `progresskpabs` | `LS_PROGRESS_BUCKETS` and `LS_PROGRESS_COEFF` |
| Mode that loads a coefficient file (`f64` LE) and quantizes to Q16 to compute progress | `progresskpabsq16` | `LS_PROGRESS_BUCKETS` and `LS_PROGRESS_COEFF` |

- `LS_PROGRESS_BUCKETS` specifies the bucket count used during training. The range is 1-16 and must not exceed the model's stored bucket count.
- `LS_PROGRESS_COEFF` specifies the progress coefficient file used to train that model. Not needed when the bucket count is 1.
- For `kingrank9`, set `LS_PROGRESS_BUCKETS` to 0 (unset) and leave `LS_PROGRESS_COEFF` unset.
- Because `progresskpabs` and `progresskpabsq16` produce different calculation results, do not substitute one for the other even with the same coefficient file.
- Choose `LS_BUCKET_MODE` to match the training tool and model mode. `progresskpabsq16` compares the sum of Q16 coefficients against per-bucket-count logit thresholds. With the BulletOu format, which quantizes into 256 levels before routing, routing matches only when the bucket count is 1, 2, 4, 8, or 16; for other counts (such as 3), it does not match the training side.
- Combining k3k3 with progress is not supported.

Support for SFNN routing modes is separate from file format compatibility.
YaneuraOu SFNN format files must be converted into a format rshogi can load.
Use tatara's [`net_from_yo`](https://github.com/SH11235/tatara/blob/main/docs/net-from-yaneuraou.md) for conversion.
The native evaluation path in tools also supports all 3 modes.
See [LayerStacks routing support in tools](../crates/tools/docs/nnue-routing.md) for supported targets and usage.
