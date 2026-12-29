<!-- i18n-source: a2a2e966dec9699aa82e60f002a2c78cb0c3d71e -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi tools

Command-line tools for shogi engine match evaluation, training data generation and processing, performance measurement, and opening book curation.

## Find by Task

| What you want to do | Entry point |
|---|---|
| Compare engines via matches | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| Resume from a game record and play 1 game | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| Tune search parameters with SPSA | [spsa](docs/spsa.md) / [Runbook](docs/spsa_runbook.md) |
| Measure the effects of multiple feature switches and coefficients in one set of games | [spsa measurement](docs/spsa.md#摂動だけを掛けて主効果を測る) / [spsa_main_effects](docs/spsa_main_effects.md) |
| Generate training data | [gensfen](docs/gensfen.md) / [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| Process, preprocess, or rescore training data | [How to choose data processing tools](docs/pack_tools.md) / [preprocess_psv](docs/preprocess_psv.md) / [rescore_psv](docs/rescore_psv.md) |
| Blend NNUE evaluations with the original training labels for distillation | [psv_dual_label distill-scores](docs/psv_dual_label.md#nnue-の静的評価から蒸留用の-sidecar-を作る) |
| Create data for DL training | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| Measure search speed and compare two engines during search | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| Compare inference statistics for deep learning engines | [search_only_ab](docs/search_only_ab.md#dl-エンジンを訪問数で比べる) |
| Verify search result agreement | [compare_nodes](docs/compare_nodes.md) |
| Measure tsumeshogi solving time and check compositions for cooks, non-unique moves, and equal-length alternative defenses | [mate_bench](docs/mate_bench.md) |
| Measure DL policy/value agreement and training data overlap | [dl_accuracy](docs/dl_accuracy.md) |
| Diagnose or convert NNUE networks | [eval_sfens](docs/eval_sfens.md) / [resize_nnue_threat](docs/resize_nnue_threat.md) / [permute_nnue_ft](docs/permute_nnue_ft.md) |
| Edit opening books repeatedly while preserving original values | [book_merge](docs/book_merge.md) |
| Search and register opening book trees | [book_mine tree](docs/book_mine.md#tree-台帳を共有する独立した木) |
| Reduce simultaneous searches of the same position across multiple machines | [book_mine tree serve](docs/book_mine.md#複数台での局面予約) |
| Output a snapshot of a tree still being searched and the positions to search next (`--memo-dir` reuses previous checks) | [book_mine tree estimate --snapshot-root](docs/book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) |
| Audit and export opening book master data (registration and addition verify that ply parity matches the side to move) | [book_mine](docs/book_mine.md#元データの管理) |
| Match other players' games against the book's main lines and, based on wins, draws, and losses per exit, find exits and games where the result contradicts the book value, shallow exits where the opponent's book continues further, and games with a favorable evaluation at the exit position | [book_mine master game-exits](docs/book_mine.md#master-game-exits-他者の対局を-main-の線に当てた出口) |
| Follow the main line of the opening book and find moves that break repetition cycles | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| Verify opening book options before a match | [book_option_check](docs/book_option_check.md) |
| Call tools from a GUI or script | [Calling tools from other programs](docs/job-interface.md) |
| Browse other tools | [Full tool reference by purpose](docs/tools-reference.md) |

## Build and Run

Run these commands from the repository root. For the required Rust environment, see [Build Instructions](../../docs/build.en.md). The examples below use Bash / Git Bash; on Windows, executable files have a `.exe` extension.

```bash
cargo build --release -p tools --bin benchmark
cargo run --release -p tools --bin benchmark -- --help
```

Normally, specify only the tool you need with `--bin`. Omitting `--bin` builds all binaries enabled by the active features.

### Features and Extra Build Options

By default, `nnue-arch`, `dlshogi-onnx`, and `kifu-player` are enabled. `kifu-player` enables the game viewer `kifu_player` and CSA replay support (`csa-replay`). Refer to the table below only when you need non-default build settings.

| Purpose | Setting / Reference |
|---|---|
| Build without TUI, ONNX, or CSA replay dependencies | `--no-default-features --features nnue-arch` (excludes `kifu_player`, `ek_testset`, `nyugyoku_metrics`, and ONNX tools) |
| Build `prepack_nnue` | `--features prepacked-nnue` |
| Sample search tree positions with static evaluations | `--features search-tree-sample`. See [gensfen](docs/gensfen.md) |
| Build faster for a single NNUE architecture | [Single-architecture build](docs/rescore_psv.md#単一構成の-build) |
| Inspect non-default LayerStacks dimensions in diagnostic tools | `--features layerstacks-<size>`. See [NNUE Supported Architectures](../../docs/nnue-supported-architectures.en.md#layerstacks) |
| Configure LayerStacks routing and progress coefficients | [LayerStacks routing table](docs/nnue-routing.md) |
| Check ONNX input formats and supported tools | [ONNX Model Inputs](docs/onnx-models.md) |

## Quick Start

### Verify Search Behavior

Run a short search using material evaluation with no external model required. This prints NPS to the console and saves a JSON result under `benchmark_results/`.

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

For NNUE performance comparisons, specify `--nnue-file` and any required routing options. See [benchmark](docs/benchmark.md) or [search_only_ab](docs/search_only_ab.md) for how to align measurement conditions.

### Match Two Engines and Analyze Results

Prepare two USI engines with their evaluation functions and initial settings configured.

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"

cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

- `--games 10` plays 10 games per direction, totaling 20 games with swapped colors. Specify a new output directory when re-running.
- For strength evaluation, prepare a start-position file (one position per line) and pass it with `--startpos-file`. Without it, every game starts from the initial position.
- See [tournament](docs/tournament.md) for comparing different evaluation files with the same binary, running SPRT, and handling interruptions or errors.
- Depending on your match setup, see also [NPS-based clock scaling](docs/tournament.md#機械の速さによる時計の補正---nps-scaling), [ponder and CPU allocation](docs/tournament.md#相手手番の思考ponder), and [resident engines and memory](docs/tournament.md#エンジンの常駐数とメモリ).
- See [analyze_selfplay](docs/analyze_selfplay.md) for how incomplete logs are handled and how to check engine startup memory page types.

### Generate and Shuffle Training Data

Store training data, NNUE models, and progress coefficients in a shared directory outside the repository, and set its path in the `SHOGI_DATA` environment variable. In the example below, prepare `$SHOGI_DATA/nnue/model.bin` beforehand.

```bash
: "${SHOGI_DATA:?Please set SHOGI_DATA}"
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"

cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

- `gensfen` writes `gensfen.psv` and a result JSONL to the output directory. `shuffle_psv` processes data in chunks to bound memory usage.
- See [gensfen](docs/gensfen.md) and [shuffle_psv](docs/shuffle_psv.md) for interruption and resume behavior.
- For LayerStacks models that require progress coefficients or routing options, follow [startup configuration requirements](docs/nnue-routing.md#起動時の設定条件).
- Model training is performed with an external trainer. For NNUE training, see [tatara](https://github.com/SH11235/tatara).

For related training-data workflows, see the documents below:

| Purpose | Reference |
|---|---|
| Generate HCPE3 training data from MCTS self-play | [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| Rescore PSV positions (including TensorRT with CUDA Graph) | [rescore_psv](docs/rescore_psv.md) |
| Extract entered-king positions and replace scores | [psv_entered](docs/psv_entered.md) |
| Convert PSV or HCPE3 to DL training rows | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| Blend ONNX predictions into HCPE3 policy and evaluation labels. Mate scores (absolute value of 30,000 or more) are preserved | [relabel_hcpe3](docs/relabel_hcpe3.md) |
| Review the end-to-end training data addition pipeline | [Training data addition pipeline](docs/training_data_pipeline.md) |

## General Notes

- Check CLI options with `cargo run --release -p tools --bin <name> -- --help`. For tools that require extra features, pass the same `--features` flags used when building.
- Shared input file collection returns an error instead of silently skipping unreadable directories.
- Output protection, overwrite, and resume semantics vary by tool. Check each tool's documentation.
- Floodgate HTTPS fetching uses the OS certificate store; in minimal Linux containers, install `ca-certificates`. Cryptography uses `ring`, so building requires a C compiler (CMake and NASM are not required).

## Related Documentation

- [Full tool reference by purpose](docs/tools-reference.md) / [Command examples](examples/README.md)
- [HCPE 38-byte format and padding](docs/hcpe-format.md) / [LayerStacks routing and progress coefficients](docs/nnue-routing.md) / [ONNX Model Inputs](docs/onnx-models.md)
- [CSA client instructions](../rshogi-csa-client/examples/README.md)
- CSA log analysis and KIF conversion: [analyze_selfplay](docs/analyze_selfplay.md) / [jsonl_to_kif](docs/jsonl_to_kif.md)
- Policy/value inference and MCTS crates: [rshogi-dl](../rshogi-dl/README.en.md) / [rshogi-dl-usi](../rshogi-dl-usi/README.en.md)
