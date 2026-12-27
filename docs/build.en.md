<!-- i18n-source: e041ec2522cce76724714bfa8e3fe67c2e3d1a9e -->
[日本語](build.md) | **English** | [简体中文](build.zh-CN.md) | [繁體中文](build.zh-TW.md)

# Build Guide

This guide summarizes the build instructions for the rshogi-usi binary and the `cargo xtask` workflow
for managing multiple NNUE architecture binaries.
For crates.io publishing and engine release procedures, see [RELEASING.md](../RELEASING.md).

## Table of Contents

- [Prerequisites](#prerequisites)
- [Typical Workflows](#typical-workflows)
- [Choosing a Preset Edition](#choosing-a-preset-edition)
- [cargo xtask Reference](#cargo-xtask-reference)
- [Build Manifest](#build-manifest)
- [WebAssembly Target in xtask](#webassembly-targets-in-xtask)
- [Choosing a Build Profile](#choosing-a-build-profile)
- [Relationship with Existing Build Scripts](#relationship-with-existing-build-scripts)

## Prerequisites

- Rust toolchain (stable, following `rust-toolchain.toml`)
- Linux / macOS / Windows. On x86_64 Windows / Linux, `target-cpu=native` in `.cargo/config.toml`
  enables instructions matching the build CPU. When distributing to another machine,
  build with settings appropriate for the target CPU. AVX2 is not required for parallel search.
- Provide an NNUE model separately (specified at startup via `setoption name EvalFile value <path>`)
- When running **LayerStack (LS) presets** (`edition-layerstacks*` and `edition-universal`),
  explicitly specify the bucket routing matching the model. For `progresskpabs` models, specify:
  `setoption name LS_BUCKET_MODE value progresskpabs`,
  `setoption name LS_PROGRESS_BUCKETS value <training bucket count>`, and
  `setoption name LS_PROGRESS_COEFF value <progress.bin path>` (not required when the bucket count is 1).
  For models that select from 9 buckets based on the relative rank of both kings,
  specify only `setoption name LS_BUCKET_MODE value kingrank9`,
  keeping `LS_PROGRESS_BUCKETS=0` and leaving `LS_PROGRESS_COEFF` unset.
  Whether the `nnue-progress-diff` feature is enabled does not change whether routing settings are required. Single HalfKX presets
  (`edition-halfkp-*` /
  `edition-halfka_hm_merged-*`, etc.) do not use the LS path and do not require this.
  Place models in `$SHOGI_DATA/nnue/` and progress coefficients in `$SHOGI_DATA/progress/`.
  For differences between routing modes including `progresskpabsq16` and their configuration requirements, see
  [NNUE Supported Architectures](nnue-supported-architectures.en.md#configuring-the-routing-mode).

## Typical Workflows

### Development / Debug Build (1 binary)

```bash
# Default is edition-universal (runtime dispatch across all architectures)
cargo build --release

# Unit tests
cargo test
```

The CI `test` job runs tests with [cargo-nextest](https://nexte.st/) (with the `ci-test` profile). You can run
them locally with the same runner. Since doctests are not covered by nextest, run them separately.

```bash
cargo install cargo-nextest --locked
cargo nextest run --workspace
cargo test --workspace --doc
```

`cargo build --release` generates `target/release/rshogi-usi` (`.exe` on Windows). Note that this is a working location
and will be overwritten if you rebuild with a different preset.

### CI and Dependency Auditing

`Rust CI` runs verification on pull requests and on pushes to `main` that modify Rust sources, Cargo settings,
`rust-toolchain.toml`, etc. `Security Audit` inspects dependencies with `cargo audit --deny warnings`
and also runs standalone on the default branch every day at 03:17 UTC. The scheduled audit uses a separate
concurrency group from regular builds and tests, allowing it to detect new advisories for unchanged dependencies.

The check for environment-specific paths in tracked files, along with its passing and failing test cases, can be run as follows.
On Windows, use Git Bash in the same environment as native Git.

```bash
bash scripts/check-tracked-abs-paths.sh
bash scripts/test-check-tracked-abs-paths.sh
```

The check covers the roots defined in `check-tracked-abs-paths.sh` and excludes untracked files.
It also exits with a non-zero status if Git cannot be launched, the repository cannot be identified, or the index cannot be read.

### Keeping Multiple Architecture Binaries (selfplay / SPRT / tournament)

Using `cargo xtask`, you can place each preset under `engines/` with a distinct name:

```bash
# List available presets
cargo xtask list-editions

# Build 1 preset (placed at engines/rshogi-usi-<preset>)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# Build multiple presets sequentially (comma-separated or repeated --edition)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt,layerstacks-halfka_hm_merged-1536x15x32-threat
cargo xtask build --edition X --edition Y

# Build all presets shown by list-editions
cargo xtask build --all-presets

# Add an opt-in feature orthogonal to the Edition axis (placed at engines/rshogi-usi-<preset>+mimalloc)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc

# Display a table of binaries and manifests under engines/
cargo xtask list-binaries
```

After building, `<binary>.meta.toml` is written next to each binary (recording commit hash / profile /
built_at / rustc, etc., for traceability).

## Choosing a Preset Edition

A preset edition is a build target that uniquely specifies the network architecture + LayerStack configuration + activation,
structured as 5 categories × multiple concrete presets.

| Category | Use Case | Example Preset Names | Included Architectures |
|---|---|---|---|
| **universal** | App / development, header-driven dynamic inference | `edition-universal` | HalfKX / LS, all 5 FTs, arbitrary dimensions |
| **HalfKX family** | Dispatch legacy NNUE families (HalfKP / HalfKa\*) | `edition-halfkx`, `edition-halfkx-any` | All HalfKX variants |
| **HalfKX specific** | Dedicated to a single HalfKX architecture | `edition-halfkp-crelu`, `edition-halfka_hm_merged-screlu` | Fixed to 1 architecture |
| **LayerStack family** | Dispatch all LS FTs / sizes / exts | `edition-layerstacks`, `edition-layerstacks-any-any-any` | LS configurations included in the build |
| **LayerStack specific** | Dedicated to a single LS configuration, for tournaments | `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt`, etc. | Fixed to 1 configuration |

### Which One to Choose (Typical Cases)

| Situation | Preset to Choose | Reason |
|---|---|---|
| `cargo build` works fine for your needs | `edition-universal` (= default) | Configures supported models at runtime |
| Running SPRT / selfplay with the same NNUE model | specific preset (e.g., `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt`) | Dedicated build narrowed to the model configuration |
| Switching between several HalfKX models | `edition-halfkx-any` | Covers all HalfKX variants including activations in 1 binary |
| Switching between LS models of different sizes | `edition-layerstacks-any-any-any` | Runtime dispatch over size / ext |
| Testing all architectures / arbitrary sizes together | `edition-universal` | Consolidates supported families into 1 binary via header-driven dispatch |

The generic implementation in `edition-universal` dynamically configures buffers and dense layers
to match the dimensions of HalfKX and LayerStacks. HalfKX prioritizes known payload sizes and uses the header dimensions when unmatched.
LayerStacks uses the header dimensions. Therefore, you do not need to add Cargo features and binaries
every time new dimensions are introduced. It handles HalfKP / HalfKaSplit /
HalfKaMerged / HalfKaHmSplit / HalfKaHmMerged, HalfKX CReLU / SCReLU /
PairwiseCReLU, LayerStacks PSQT / Threat profile 0 / EffectBucket, and
KingRank9 / ProgressKPAbs / ProgressKPAbsQ16 bucket modes.
For dimension ranges and format constraints, see [NNUE Supported Architectures](nnue-supported-architectures.en.md).

In builds where static slots coexist, non-extended nets with matching FT and dimensions are loaded with the static implementation.
The generic implementation is used when PSQT, Threat, effect buckets, `ls_bucket=` specification, prepacked, architecture override, or
`nnue-progress-diff` is enabled. You can check the implementation via
`NNUE LayerStack implementation=static|dynamic` in the rshogi-usi load log.

On the other hand, family / specific presets continue to use the const-generic implementation. For tournaments, selfplay,
SPRT, and other workloads using the same model for long periods, choose a specific preset to get
SIMD optimizations and dispatch elimination. The purpose of universal is model compatibility and distribution size,
not replacing fixed editions.

### Naming Convention

Preset names follow the `edition-{arch_class}-{slots...}` format:

- HalfKP: `edition-halfkp-{activation}`
- HalfKa\* (4 variants): `edition-{arch}-{activation}`
- LayerStack: `edition-layerstacks-{ft}-{size}-{ext}`
- HalfKX family alias: `edition-halfkx` / `edition-halfkx-any`
- LS family alias: `edition-layerstacks[-any-any-any]`
- universal: `edition-universal`

The middle number in LayerStacks `{size}` and Cargo feature `layerstacks-{size}` is the number of
activated outputs of `fc_0` excluding the shortcut. For example, `2304x15x64` has 15 activated outputs and
1 shortcut in `fc_0`, and `l2` in the NNUE header is `16`, which is the total number of outputs.

### Slot Value Semantics

| Slot Value | Meaning |
|---|---|
| Concrete value (`1536x15x32`, `psqt`, `crelu`, `halfka_hm_merged`, etc.) | Fixed at compile time; values other than this are unsupported |
| `none` (ext slot only) | **Explicitly** specifies no extensions (distinct from omission) |
| `any` | Runtime dispatch; includes all candidates along that axis in the build |

| Slot Type | Concrete Values | `none` | `any` |
|---|---|:---:|:---:|
| activation (HalfKX) | `crelu` / `screlu` / `pairwise` | ✗ | ✓ |
| ft (common to LS / HalfKX) | `halfkp` / `halfka_split` / `halfka_merged` / `halfka_hm_split` / `halfka_hm_merged` | ✗ | ✓ |
| size (LS) | Choose from the [11 supported configurations](nnue-supported-architectures.en.md#layerstacks) | ✗ | ✓ |
| ext (LS) | `psqt` / `threat` / `psqt_threat` / `threat256` / `threat512` / `threat768` / `threat_symdedup` / `threat512_symdedup` / `threat512_center_symdedup` / `threat512_compact_symdedup` / `threat512_compact_direct` | ✓ | ✓ |

- Omitting slots is not allowed except for the aliases `edition-halfkx` / `edition-layerstacks`. Write `any`
  when you want to dispatch across all candidates.
- The ext slot turns ON only the listed extensions and turns OFF unlisted extensions. Multiple extensions are joined
  with `_` in alphabetical order (`psqt_threat`).
- `threat256` is a static edition using 256-column Threat with 1536x15x64.
- `threat512` is a static edition using 512-column Threat with 1024x15x64 / 1536x15x32 / 1536x15x64 / 2304x15x64.
  `threat768` uses 768-column Threat with 1024x15x64 / 1536x15x64 / 2304x15x64. For format and conversion, see
  [`resize_nnue_threat`](../crates/tools/docs/resize_nnue_threat.md).
- `edition-halfkx` is shorthand for `edition-halfkx-any`, and `edition-layerstacks` is shorthand for
  `edition-layerstacks-any-any-any`. Check available presets with `cargo xtask list-editions`.
- Slots are separated by `-`, and compound words within a slot use `_` (the same architecture as `halfka-hm-merged` in tatara
  is written as `halfka_hm_merged`).

## cargo xtask reference

### `cargo xtask build`

Builds a preset edition and places it under `engines/`.

```
cargo xtask build [--edition <preset>[,<preset>...]] [--all-presets]
                  [--profile <name>] [--features <name>[,<name>...]] [--target <WASM target>]
```

- `--edition <name>` : preset edition (`edition-` prefix optional). Multiple values can be specified
  (comma-separated or repeated `--edition`).
- `--target <target>` : `wasm32-wasip1` / `wasm32-unknown-unknown`. Native if omitted.
  See [WASM target instructions](#webassembly-targets-in-xtask) for flags and output filenames.
- `--all-presets`    : sequentially builds all presets from `list-editions`. Mutually exclusive with `--edition`.
- `--profile <name>` : cargo profile. Default is `production` (LTO=fat, Full LTO,
  single codegen unit). `release` is for dev iteration (thin LTO), `profiling` is
  release with detailed debug info, `production-profiling` is an analysis profile that adds
  line info to the production optimization settings. `dev` is cargo's default debug build.
- `--features <name>` : opt-in features of rshogi-usi to enable in addition to the edition.
  Multiple values can be specified (comma-separated or repeated `--features`). Applied to all target editions
  (can also be combined with `--all-presets`). See "Additional features" below for details.

After building, `engines/rshogi-usi-<edition slug>` and `<binary>.meta.toml` are generated as a pair.

#### Additional features (`--features`)

Builds a preset edition layered with opt-in features orthogonal to the edition axis (`mimalloc` / `prepacked-nnue` / `search-stats` /
`nnue-stats` / `tt-trace` / `diagnostics` / `allocation-stats` / `tt-write-stats`, etc.). Allowed names are those defined under `[features]` in
`crates/rshogi-usi/Cargo.toml`, and the following are rejected:

- Names that do not exist in rshogi-usi
- `default` (xtask pins a single edition using `--no-default-features`)
- `edition-*` (specify editions with `--edition`)
- Edition components: features bundled by any preset edition of rshogi-core
  (`mode-*` / `layerstack-arch` / `ft-*` / `layerstacks-<dims>` / `nnue-psqt` /
  `nnue-threat` / `nnue-effect-bucket` / `nnue-progress-diff`, etc.).
  Select the corresponding preset via `--edition` to avoid creating a binary whose actual configuration mismatches its edition name.
- NNUE architecture families: names starting with `threat-profile-*` / `threat-width-*` / `effect-bucket-*` are rejected
  by family regardless of whether they are bundled in a preset (since they change Threat dimensions or EffectBucket shape,
  they must only be selected via an edition; this also prevents adding a preset from changing which names are accepted).

Mutual exclusions between features (such as `mimalloc` and `allocation-stats`) are not checked by xtask
and are detected as cargo build errors.

`use-lazy-evaluate` reuses the TT evaluation score on non-PV nodes on a TT hit instead of re-evaluating NNUE.
Because using the evaluation score of a different position on a transposition table collision changes the search tree,
search node counts and moves can differ when the feature is disabled. It is enabled in default Cargo builds and in `cargo xtask build`.
xtask still accepts an explicit `--features use-lazy-evaluate`. When using Cargo with `--no-default-features`, include `use-lazy-evaluate` alongside the edition to enable it.
On a node that reuses a TT evaluation score, just like on an EvalHash hit, the NNUE accumulator is not updated; a descendant node evaluated later
either applies incremental updates from an already-computed ancestor or performs a refresh. For threat / HalfKX family nets where ancestor traversal only reaches the parent,
this increases refreshes accordingly. The progresskpabs bucket is also recomputed from all pieces at that descendant.

#### Embedding SPSA parameters

Passing an absolute path to a `.params` file via the environment variable `RSHOGI_EMBED_SPSA_PARAMS` when building embeds those values into the executable
as the search default values. You can distribute an executable that runs with tuned values without bundling a `.params` file.

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset>
```

- Applied at startup, treating search constants as fixed values.
  Tuning `SPSA_*` / `SPSA_NET_*` options are not advertised via `usi` (they do not appear in the GUI settings screen, and the GUI will not send back default values
  that overwrite the embedded values). They can still be overridden by name with `setoption`, or pinned with `engine_options.txt`.
  A file specified via `SPSAParamsFile` or an adjacent `spsa.params` is also loaded on top of them.
- Because rshogi tools (`spsa`, `tournament`, etc.) only send `setoption` for options advertised by `usi`,
  `--usi-option SPSA_*=...` will not reach an executable with embedded parameters. `spsa` stops with an error if the constants to tune are not advertised.
  Use a build without embedded parameters for tuning or games with modified constants.
- Values are converted to numbers and embedded at build time; the text of `.params` is not left in the executable.
- At startup, `info string SPSA params embedded: N parameters (clamped: M)` is printed to stdout, where M is the number of out-of-range values that were clamped. Lines with unrecognized names trigger a warning.
  Specifying a file with no value lines aborts the build.
- Because embedded values change search results, `+embedded-spsa-<content hash>` is appended to the end of `rshogi-usi --source-version`
  (only when built in a git working tree where the source ID can be determined; otherwise it becomes `unknown`, just like other features).
- Relative paths would resolve from the build script's working directory (the crate directory), diverging from intent, so only absolute paths are accepted.

#### Fixing search parameters for speed (`fixed-search-params`)

Adding `fixed-search-params` when embedding SPSA values turns the parameters read during search into compile-time constants.
With the same values, search results do not change and the search runs faster: single-thread NPS rose by about 3%
(measured on a Ryzen 9 9955HX with AVX-512, in one PGO + BOLT configuration). It is disabled by default.

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset> --features fixed-search-params
```

- `RSHOGI_EMBED_SPSA_PARAMS` is required; the build stops without it. Values are interpreted as described in the section above.
- The parameters cannot be changed after startup. If `setoption`, `SPSAParamsFile`, an adjacent `spsa.params`, or `engine_options.txt`
  specifies a value different from the embedded one, it is not applied and
  `info string Warning: ... this build has fixed search parameters` is printed. Identical values are accepted silently.
- It cannot be used for tuning (SPSA) or games with modified parameters. `SPSA_NET_*` (evaluation weight corrections) can still be changed.
- `rshogi-usi --source-version` includes `fixed-search-params` along with the hash of the embedded values.

#### Changing the engine name

Passing the environment variable `RSHOGI_ENGINE_NAME` when building changes the engine name (`id name`) returned to `usi`.
If unspecified, it is `RAMU`. This lets you distinguish executables with different evaluation function sizes when registering them in the same GUI.

```bash
RSHOGI_ENGINE_NAME="RAMU 2304" cargo xtask build --edition <preset>
```

- Leading and trailing whitespace is trimmed. Names containing control characters such as newlines (including leading or trailing ones) stop the build.
- The name is output as UTF-8 as-is, so Japanese or other non-ASCII characters may become garbled depending on the GUI. ASCII names are recommended.
- Because the engine name does not change search results, it is not included in `--source-version`.

#### Naming convention

- native: `engines/rshogi-usi-<edition slug>[+<feature>...][.exe]`
- WASM: `engines/rshogi-usi-<edition slug>[+<feature>...]--<target>.wasm`

- `<edition slug>` = preset edition with the `edition-` prefix stripped
- `+<feature>` = features added via `--features`. Sorted alphabetically and deduplicated, so
  the same configuration gets the same name regardless of the order specified. Nothing is appended if none are added. Because edition names
  use `-` as slot separators and `_` for compound words within slots, and feature names also contain `-`,
  `+` is used as a separator that collides with none of them.
- Native builds append the `.exe` extension on Windows (empty on Linux/macOS). WASM always uses `.wasm` regardless of host.

Example:
```
edition=edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt

edition=edition-layerstacks-halfka_hm_merged-1536x15x32-none, features=search-stats,mimalloc
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc+search-stats
```

### `cargo xtask list-editions`

Extracts and lists `edition-*` presets from rshogi-core's Cargo.toml.
Also useful for discovering newly added presets.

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

Formats and displays binaries under `engines/` together with their manifests. The commit IDs below are illustrative examples.

```bash
$ cargo xtask list-binaries
BINARY                                            EDITION                                        PROFILE     COMMIT    AGE  SIZE    STATUS
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt    edition-layerstacks-halfka_hm_merged-1536x15x32-psqt    production  0123abcd  2h   2.9 MB  current
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-threat  edition-layerstacks-halfka_hm_merged-1536x15x32-threat  production  4567cdef  5d   2.8 MB  stale
```

STATUS column:

| Value | Meaning |
|---|---|
| `current` | Commit recorded in the manifest matches HEAD |
| `stale`   | Built from a different commit than HEAD (outdated) |
| `dirty`   | Working tree was dirty when the manifest was recorded |
| `(no manifest)` | Binary not built via xtask (`.meta.toml` missing, manually placed by the user) |
| `(manifest broken)` | `.meta.toml` exists but failed to parse (also outputs a warning to stderr) |

## build manifest

Builds via xtask write `engines/<binary>.meta.toml` in the same directory. This is a manifest
for tracking afterward which commit and profile produced a given binary.

Example (commit ID is illustrative):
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

Only when built with `--features` is `features` inserted after `edition`
(in builds without extra features, the field itself is omitted, resulting in the same content as the example above):

```toml
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-none"
features = ["mimalloc"]
```

The EDITION column of `cargo xtask list-binaries` also displays additional features in the same
`<edition>+<feature>` format as the binary name.

When `--target` is specified, fields such as `target = "wasm32-wasip1"` are also recorded.
This is omitted in native builds, and older manifests can be read as having no target.

Older v1 manifests (containing a `flavor` field) can also be read by `cargo xtask list-binaries`
without parse failures (serde silently ignores unknown fields by default).

| field | Description |
|---|---|
| `schema_version` | Manifest schema version (currently 1) |
| `edition` | Full name of the preset edition used for the build |
| `features` | Features added via `--features` (sorted and deduplicated). Field itself is omitted if none were added |
| `profile` | Cargo profile name |
| `commit` | Output of `git rev-parse HEAD`. `"unknown"` + stderr warning if retrieval fails |
| `commit_dirty` | Whether `git status --porcelain` was non-empty at build time |
| `built_at` | Build completion timestamp (Local TZ, RFC3339) |
| `rustc` | Output of `rustc --version`. `"unknown"` + stderr warning if retrieval fails |
| `binary` | Filename of the sibling binary |

The manifest is used for post-hoc verification after selfplay/SPRT ("Which commit produced the binary that gained +93 Elo?", "Was it a dirty build?").

## Choosing a build profile

Profiles defined in `Cargo.toml`:

| profile | Use case | Settings |
|---|---|---|
| `dev` (default) | Debugging / unit tests | `opt-level=1`, `target/debug/` |
| `release` | Dev iteration, lightweight perf comparison | `opt-level=3`, thin LTO, `target/release/` |
| `profiling` | Perf measurement (release + debug info) | release + retains debug info |
| `production` | Production deployment / fair NPS comparison | Full LTO, codegen_units=1, `panic=abort`, `target/production/` |
| `production-profiling` | Mapping hotspots to source lines under production settings | Inherits production, `debug="line-tables-only"`, `strip="none"` |

To map hotspots under production settings to source lines, build for example as follows.

```bash
cargo run --release -p xtask -- build \
  --edition layerstacks-halfka_hm_merged-1536x15x32-none \
  --profile production-profiling
```

It retains only line information and is not intended to provide detailed variable or type debug information.
On Windows MSVC, the corresponding PDB is kept in `target/production-profiling/`.
xtask only copies the executable and manifest to `engines/`; the PDB is not included.
Back up the target executable together with its corresponding PDB before they are overwritten by a rebuild.
When analyzing the binary in another location, also prepare the PDB from the same build.
Because debug info can change code layout, the binary and speed may not be completely
identical to production. For speed A/B comparisons, match the profile on both sides and do not mix in analysis builds.

The default `--profile` for xtask is `production`. Match profiles for playing-strength comparisons such as SPRT.

For PGO builds, see `scripts/build_pgo.sh` (targeting +6-7% NPS, for final tuning before production measurements).

## Relationship with existing build scripts

- `scripts/build_pgo.sh`: Consolidates profile-generate → benchmark → profile-use → build.
  PGO builds are outside the scope of xtask integration. Run `bash scripts/build_pgo.sh --verify` directly.
- `scripts/build_*.sh`: Ad-hoc build scripts work by directly specifying readable atomic feature names
  (`layerstack-arch` / `layerstacks-*` / `nnue-psqt` / `nnue-threat`).

Directly specifying `cargo build --features <atomic feature>` is also supported,
but new users are recommended to go through a preset edition (`cargo xtask build --edition <name>`).

Tools (such as `rescore_psv` and `gensfen`, which directly call rshogi-core's NNUE evaluation and search) can also
be built for a single configuration using `--no-default-features` and atomic features. This is faster than the default build. For instructions,
see [Single-configuration build of rescore_psv](../crates/tools/docs/rescore_psv.md#単一構成の-build).

## LayerStacks with L2=64

`layerstacks-halfka_hm_merged-3072x15x64-none`,
`layerstacks-halfka_hm_merged-2304x15x64-none`,
`layerstacks-halfka_hm_merged-1536x15x64-none`, and
`layerstacks-halfka_hm_merged-1024x15x64-none` are dedicated editions for L1 layer output 16 and L2 layer output 64 (`l2=16,l3=64` in the header).
Choose the edition whose FT width and L2 width match the model.
`edition-universal` reads dimensions from the header and handles both L2=32 and L2=64.

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-3072x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1024x15x64-none --profile production
```

For nets with Threat, choose the edition that matches the FT width and the header's `ThreatWidth`.
The full-width rows apply when `ThreatWidth` is omitted or explicitly set to the FT width.
The editions with FT widths 1536, 2304, and 3072 listed in this section include `nnue-progress-diff`.

| FT width | Threat width | edition |
|---:|---:|---|
| 1024 | Full width | `layerstacks-halfka_hm_merged-1024x15x64-threat` |
| 1024 | 512 | `layerstacks-halfka_hm_merged-1024x15x64-threat512` |
| 1024 | 768 | `layerstacks-halfka_hm_merged-1024x15x64-threat768` |
| 1536 | Full width | `layerstacks-halfka_hm_merged-1536x15x64-threat` |
| 1536 | 256 | `layerstacks-halfka_hm_merged-1536x15x64-threat256` |
| 1536 | 512 | `layerstacks-halfka_hm_merged-1536x15x64-threat512` |
| 1536 | 768 | `layerstacks-halfka_hm_merged-1536x15x64-threat768` |
| 2304 | Full width | `layerstacks-halfka_hm_merged-2304x15x64-threat` |
| 2304 | 512 | `layerstacks-halfka_hm_merged-2304x15x64-threat512` |
| 2304 | 768 | `layerstacks-halfka_hm_merged-2304x15x64-threat768` |

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat512 --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-threat768 --profile production
```

On AVX2 or higher environments, the dedicated path for L2 layer output 32 uses a 32-wide fused output kernel. For output 64,
it fuses activation with the output layer dot product, processing 64 elements at once when AVX512BW is enabled. If VNNI is available, it uses 4-way multiply-accumulate instructions.
On other AVX2 environments, it processes 32 elements at a time and performs a single horizontal addition at the end. No per-evaluation heap allocation is performed.

## LayerStacks-DenseConcat

LayerStacks-DenseConcat activates all 16 outputs of `fc_0` and passes 160 elements to `fc_2`.

For models with `Head=DenseConcat,` in the header, use a fixed edition matching the FT type, FT width, and Threat width.
HalfKaMerged presets exist only for FT width 1024 / 1536 with Threat 512; all other presets are for HalfKaHmMerged.
All configurations include `nnue-progress-diff`.

| Threat | xtask preset for 1024-16-64 | xtask preset for 1536-16-64 | xtask preset for 2304-16-64 |
|---|---|---|---|
| None | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-none` |
| Full width | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat` |
| 256 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat256` | — |
| 512 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat512` |
| 768 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat768` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat768` |

For full Threat models with `PinnedPieces=1`, specify the corresponding static Threat edition together with `king-features`.
For 1536×16×64 with Threat width 512, use
`--no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512,king-features`.

For FT width 768 and partial Threat width 256, use `layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256`.
To recompute a `ThreatProfile=10` model for each position, add `threat-refresh` to the static Threat edition.
For example, for FT width 768 and partial Threat width 256, build with
`cargo build --release -p rshogi-usi --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256,threat-refresh`.
This configuration can load models with either `Threat=96320` or `Threat=192640,ThreatDefended=1` (which includes defended flags).

The xtask preset for FT widths 4096 / 6144 / 8192 / 12288 is
`layerstacks-dense-concat-halfka_hm_merged-<FT width>x16x64-<suffix>`.

| FT width | No Threat | Full-width Threat | Partial-width Threat |
|---|---|---|---|
| 4096 | `none` | `threat` | — |
| 6144 | `none` | `threat` | `threat3072` |
| 8192 | `none` | `threat` | `threat2816` |
| 12288 | `none` | `threat` | — |

For each perspective, add partial-width Threat values to the leading columns of each FT half, using half the specified width per half.
Builds with AVX-512 VNNI enabled, and builds with AVX2 enabled and AVX-512 disabled, add Threat to the FT with SIMD as part of the FT output transform. Other builds add it element by element before the transform.
The per-search-thread accumulator and cache take approximately 28 MiB for 12288 full-width Threat.
The 12288 piece FT uses up to approximately 1.8 GB of weight storage after expansion, and full-width Threat uses an additional approximately 2.66 GB.
12288 full-width Threat requires a 64-bit environment.

```sh
cargo run --release -p xtask -- build --edition layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 --profile production
cargo build --release -p tools --bin eval_sfens --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072
cargo clippy -p rshogi-core --all-targets --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 -- -D warnings
```

The Cargo edition feature name is the preset name prefixed with `edition-`.
When specifying component features directly, enable `layerstacks-dense-concat-<FT width>x16x64` matching the model's FT width, along with
`mode-specific`, `layerstack-arch`, and either `ft-halfka_hm_merged` or `ft-halfka_merged` to match the model's FT, and disable default features.
For models with Threat, add `nnue-threat`, and for partial-width models, also add the corresponding `threat-width-*`.
Directly specifying component features is intended for building rshogi-core. Since tools and rshogi-usi forward features differently per crate, build them using the edition features above.
The internal dimension feature `layerstacks-<FT width>x15x64` for 4096 / 6144 / 8192 / 12288 is exclusively for DenseConcat.
`threat-width-3072` is exclusively for the 6144 fixed DenseConcat edition, and `threat-width-2816` is exclusively for the 8192 fixed DenseConcat edition; they are mutually exclusive with other partial-width features.

For models with `PSQT=` in the header, build by adding `nnue-psqt` to the edition matching the FT width and Threat width
(e.g., `cargo build --release -p rshogi-usi --no-default-features
--features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none,rshogi-core/nnue-psqt`).
Combining EffectBucket with `prepacked-nnue` is rejected at build time.

### FT widths 1024 / 1536 with Threat 512

The xtask preset is `layerstacks-dense-concat-<FT>-<FT width>x16x64-<suffix>`. Choose the suffix that matches the model's FT and ThreatProfile ID.

| Suffix | ThreatProfile ID | Threat inputs | `halfka_hm_merged` | `halfka_merged` |
|---|---|---|---|---|
| `threat512` | 0 | 216,720 | ✓ | — |
| `threat512_symdedup` | 4 | 216,720 | ✓ | — |
| `threat512_center_symdedup` | 5 | 216,720 | ✓ | — |
| `threat512_compact_symdedup` | 6 | 198,288 | ✓ | ✓ |
| `threat512_compact_direct` | 7 | 198,288 | ✓ | ✓ |

Weights cannot be reused between IDs, even when the number of inputs is the same. ID 6 mirrors Threat squares left to right depending on the king position; ID 7 does not.

CPU instructions are selected at build time. Run only the command that matches the target CPU. Builds of the same edition share an output path, so rename the first binary if you want to keep both.

```bash
ed=layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512_compact_direct
# AVX2
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo xtask build --edition "$ed" --profile production
# AVX-512 VNNI
RUSTFLAGS="-C target-cpu=x86-64-v4 -C target-feature=+avx512vnni" cargo xtask build --edition "$ed" --profile production
```

## WebAssembly targets in xtask

You can specify `--target wasm32-wasip1` or `--target wasm32-unknown-unknown`.
When omitted, it performs the standard native build. Add the target in advance with `rustup target add <target>`.

```sh
cargo xtask build --edition universal --target wasm32-wasip1 --profile dev
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --target wasm32-unknown-unknown
```

Artifacts are placed from `target/<target>/<profile>/rshogi-usi.wasm` (debug for dev) into
`engines/rshogi-usi-<edition>[+features]--<target>.wasm`.
If `CARGO_TARGET_DIR` is specified, it is located under that directory. Relative paths are resolved relative to the workspace root.
You can also check the target via the optional `target` field in the manifest and the EDITION column of `list-binaries`.
Existing native placement names and loading of older manifests remain unchanged.

WASM builds reject non-empty `RUSTFLAGS`, `CARGO_ENCODED_RUSTFLAGS`, and `CARGO_BUILD_RUSTFLAGS`.
To prevent host flags such as `target-cpu=native` from leaking in, unset them and move WASM-specific flags to
`CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS` or `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS`.
Empty global flags are stripped from the build subprocess, while target-specific flags are passed to Cargo unchanged.
This check applies only to environment variables. Settings such as `build.rustflags` in the user's Cargo config are not checked.
SIMD128 is toggled via `-C target-feature=+simd128` / `-C target-feature=-simd128` in target-specific flags.
To use the NNUE dot product for 7-bit inputs on runtimes that support Relaxed SIMD,
set `-C target-feature=+simd128,+relaxed-simd` in the target-specific flags.
Runtimes without support cannot load a module containing these instructions.
For mixed deployments, keep a separate standard SIMD128 build and check support before loading.
Artifacts with the same edition, additional features, and target overwrite each other even if their SIMD flags differ.
The manifest does not record the full rustflags.

`--features wasm-threads` can only be specified for WASM targets. This is a build option that enables the core's threaded code path;
it does not provide parallel search on WASI or browser thread pool initialization.
There is also no guarantee that `wasm32-unknown-unknown` artifacts can be embedded directly into a browser; runtime-side integration is required separately.
You can use `scripts/run_wasi.mjs` to verify startup with `MaterialLevel=1` on WASI.

## WebAssembly builds for fixed editions

On WASI, `node scripts/check_fixed_wasm.mjs` lets you verify the fixed
`1536x15x32-none` editions across 5 FTs in 10 configurations (SIMD128 on/off).
The script passes each edition feature to `cargo build -p rshogi-usi --target wasm32-wasip1 --no-default-features`
to actually link it, and runs a USI startup smoke test on each artifact.
It does not go through xtask. For setup, re-verifying a single FT, and the target directory,
see [the scripts instructions](../scripts/README.md#fixed-edition-の-wasi-起動検証).

This smoke test covers up to `usi` / `isready` with Material evaluation.
Correctness of the NNUE loader, forward pass, and search, as well as browser embedding compatibility, require separate verification.

## Planned additions (not yet covered in this document)

Planned in separate issues:

- `cargo xtask verify <binary>`: Automated verification that runs a USI smoke test (usi/isready/readyok) against an existing binary.
  Work will start after deciding the preset → recommended NNUE model mapping policy (Tier 2).
- `cargo xtask clean --stale`: Lists / removes stale binaries (destructive, with user confirmation prompt).
- Preset → model mapping table / operational documentation for SPSA-tuned binaries.

## Related documentation

- [`engines/README.md`](../engines/README.md) (binary storage policy)
- [`docs/nnue-supported-architectures.md`](nnue-supported-architectures.en.md) (list of supported NNUE architectures)
- [`docs/nnue-architecture-detection.md`](nnue-architecture-detection.en.md) (auto-detect logic)
