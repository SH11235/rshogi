<!-- i18n-source: 88650bf3c77eac89bf3e89f9feea483466e58268 -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi

A shogi engine written in Rust and a suite of tools for its development.

[![Crates.io](https://img.shields.io/crates/v/rshogi-core.svg)](https://crates.io/crates/rshogi-core)
[![Documentation](https://docs.rs/rshogi-core/badge.svg)](https://docs.rs/rshogi-core)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg)](LICENSE)

## Where to Start

| What you want to do | Where to read |
|---|---|
| Play games or analyze positions with the engine in a shogi GUI | [Using the USI Engine](#using-the-usi-engine) |
| Generate and process training data, compare playing strength through matches, run SPSA, or build and maintain opening books | [Using the Tools](#using-the-tools) |
| Have the engine play on a CSA server such as floodgate | [Using the CSA Client](#using-the-csa-client) |
| Embed the engine in a Rust app or web app | [Using as a Library](#using-as-a-library) |

## Features

### Training Data, Strength Evaluation, and SPSA Tools

- Supports generating training data (`gensfen`) and rescoring evaluation scores (`rescore_psv`). In addition to NNUE,
  external USI engines and ONNX models (whose basic plane format is compatible with distributed dlshogi models) can be used for rescoring. Processing tools such as deduplication and shuffling are also included,
  designed to handle hundreds of millions of positions.
- Supports engine-vs-engine matches and strength comparison with SPRT (a sequential testing method for determining strength differences) (`tournament`),
  SPSA (tuning parameters from match results) for search parameters and NNUE weights (`spsa`),
  and creating and inspecting opening books (`book_mine`).
- For NNUE training, use the trainer in a separate repository, [tatara](https://github.com/SH11235/tatara).
  Models trained and exported with tatara can be loaded by specifying them in `EvalFile`.

### MCTS Engine for Policy/Value Models

- Separate from the NNUE engine, there is a USI engine `rshogi-dl-usi` that searches using ONNX policy/value models.
  Inference can run on CPU, CUDA, DirectML, and TensorRT (FP16). The engine searches a single tree across multiple threads.
  It supports leaf and root mate search, tree reuse, and pondering ([Usage](#policyvalue-model-engine)).
- The model trainer (PyTorch) is located in [python/rshogi-dl](python/rshogi-dl/README.md).

### Loading Multiple Evaluation Function Models with a Single Binary

- Supports NNUE models with HalfKP, HalfKA, and HalfKA_hm input features. It can also load LayerStacks architectures,
  which switch output layers based on game phase or other criteria, as well as PSQT, Threat, and EffectBucket extensions.
- The default `edition-universal` reads the architecture and dimensions from the model header, allowing models with different architectures or dimensions
  to be loaded and compared using the same binary. When using the same model for extended runs such as tournaments or SPRT,
  you can build a binary specialized to that model's architecture ([Per-edition builds](#per-edition-builds)).
- The supported scope is summarized in [Supported NNUE Architectures](docs/nnue-supported-architectures.en.md).

### External Book File Support

- Supports text opening books `.db` (`YANEURAOU-DB2016`) and binary opening books `.ybb` (`YANE-BINBOOK-V1`) directly.
- Setting `BookOnTheFly=true` looks up each position directly from the file instead of loading the opening book into memory,
  allowing opening books too large to fit in memory to be used. Text `.db` files must be sorted lexicographically by position (SFEN).
- Book files can be layered. By placing only the positions whose moves you want to override in a small numbered file,
  that file is consulted before the original large opening book.
- Conditions for playing a book move (evaluation score difference from the best move, minimum search depth) can be configured separately for sente and gote.
  See the [rshogi-book README](crates/rshogi-book/README.en.md) for details.

### Tsumeshogi Engine

`go mate` checks whether a position has a checkmate using df-pn (a mate-specific search) and returns a mating sequence if one exists.
Choose how the search proceeds with USI options according to your purpose.

| What you want to do | Setting |
|---|---|
| Quickly check whether there is a checkmate (the sequence is not necessarily the shortest) | Default (`MateShortest=Off`) |
| Check many positions with no forced mate, such as evaluating mate threats | `MateMode=Speed` |
| Find the solution line of a tsumeshogi while verifying that it is the shortest mating sequence (excluding futile interpositions and avoiding leftover pieces at the same move count) | `MateShortest=Tsume` |
| Quickly estimate the solution line of a tsumeshogi (without verifying that it is the shortest) | `MateShortest=Estimate` |
| Find the shortest mating sequence counting all interpositions as replies | `MateShortest=All` |

`MateMode` (how the search proceeds) and `MateShortest` (how the returned sequence is found) can be combined.
The default `MateMode` value `Power` prioritizes solving long and difficult checkmates. Settings that find the shortest mating sequence
take longer than only checking whether checkmate exists.
See the [rshogi-usi README](crates/rshogi-usi/README.en.md#mate-search-go-mate) for configuration details.

### Entering-king declaration search

`go declaration` looks for a line that reaches an entering-king declaration win (or checkmate) no matter how the opponent replies. In normal games, assigning threads with
`GameDeclarationThreads` runs it in parallel in positions close to a declaration and plays the proven move (off by default).
See the [rshogi-usi README](crates/rshogi-usi/README.en.md) for details.

### Embedding in Web Apps

- The engine core is published on crates.io as `rshogi-core`. It can also be built for WebAssembly,
  supporting parallel search via `wasm-threads`. [Ramu Shogi](https://ramu-shogi.sh11235.com/) uses this setup
  to search in the browser.
- Provides an API (`AnalysisSession`) that can resume a stopped analysis from the last completed iteration.

### CSA Game Server and Client

- `csa_client` connects a USI engine to a CSA server such as floodgate, enabling continuous play without a GUI.
- A public CSA protocol game server is hosted on Cloudflare Workers (`wss://rshogi-csa-server.sh11235.com`).
  You can play games by specifying the same room ID or wait for an opponent in the lobby. It can be used both to test
  your own engines against each other from separate machines and to play against other people's engines.
- The same game server can also be run locally as a TCP server ([CSA Server](docs/csa-server/README.md)).

### Custom Rules (Optional)

- **Pass rights** - A rule allowing a player to pass a turn. Useful for handicap games or casual play
  (to evaluate pass rights during search, build with the `search-pass-rules` feature; disabled by default).

## Building and Usage

Prebuilt binaries are not provided, so build from source in a Rust environment. For prerequisites,
see the [Build Guide](docs/build.en.md#prerequisites).

In addition to the USI engine, this workspace contains tools with over 70 binaries as well as the CSA server and client.
Running `cargo build --release` without `-p` builds all of these crates, consuming significant time and disk space.
Select only what you need with `-p` and `--bin`. On Windows, executables have the `.exe` extension.

Because `.cargo/config.toml` specifies `target-cpu=native`, SIMD instructions (such as AVX2) of the build machine are enabled.
As a result, the built binary may not run on another CPU with a different instruction set. To use it on another machine,
build it on that machine.

### Using the USI Engine

```bash
# For games (production profile with maximum LTO). Produces target/production/rshogi-usi
cargo build --profile production -p rshogi-usi

# For quick verification (faster build). Produces target/release/rshogi-usi
cargo build --release -p rshogi-usi
```

Register the resulting `rshogi-usi` as an engine in a USI-compatible GUI such as Shogidokoro or ShogiGUI.
No evaluation function file is bundled, so prepare an NNUE model and specify it via `EvalFile`
(if omitted, it loads `eval/nn.bin` from the engine's working directory). Both builds use the default
`edition-universal`, which automatically detects and loads supported NNUE models at runtime. LayerStacks models also require
configuration such as the bucket dispatch method ([Supported NNUE Architectures](docs/nnue-supported-architectures.en.md)).
For a list of options, see the [rshogi-usi README](crates/rshogi-usi/README.en.md#usi-options).

### Using the Tools

Tools for generating and processing training data, comparing playing strength through matches, SPSA, and building/maintaining opening books are in the `tools` crate.
Usage instructions are in the [tools README](crates/tools/README.en.md) and the [Full Tool Reference by Purpose](crates/tools/docs/tools-reference.md).

```bash
# Select only the tool you need with --bin. Produces target/release/rescore_psv
cargo build --release -p tools --bin rescore_psv
```

Running `cargo build --release -p tools` without `--bin` builds all binaries in tools.

### Using the CSA Client

```bash
# Produces target/release/csa_client
cargo build --release -p rshogi-csa-client
```

Instructions for connecting to floodgate and joining the public game server (specify `--target production` along with the time control preset name `--game-name` and
a room ID or the lobby) are in [CSA Client](docs/csa-client.en.md#joining-the-public-instance).

### Using as a Library

Add `rshogi-core` to your `Cargo.toml`.

```toml
[dependencies]
rshogi-core = "0.11"
```

Minimal search examples and NNUE loading are in the [rshogi-core README](crates/rshogi-core/README.en.md), and the API reference is on
[docs.rs](https://docs.rs/rshogi-core). For WebAssembly builds, see the
[Build Guide](docs/build.en.md#webassembly-targets-in-xtask), and for resuming a stopped analysis, see
[Position Analysis Session](docs/analysis-session.en.md).

### Entire Workspace (For Development)

```bash
# Build all crates (the USI engine detects and loads supported NNUE models at runtime)
cargo build --release

# Run tests
cargo test
```

### Per-Edition Builds

If you want to manage separate binaries per NNUE architecture in `engines/` (for selfplay, SPRT, tournaments, etc.),
use `cargo xtask` to build a separate binary for each preset edition.

```bash
# List available preset editions
cargo xtask list-editions

# Build a specific preset (placed at engines/rshogi-usi-<edition> + records .meta.toml)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# Build multiple presets at once
cargo xtask build --edition X,Y
cargo xtask build --all-presets

# Specify additional features separate from the edition (placed at engines/rshogi-usi-<edition>+mimalloc)
cargo xtask build --edition X --features mimalloc

# List binaries under engines/ (shows preset / commit / age / status)
cargo xtask list-binaries
```

See [`docs/build.md`](docs/build.en.md) for details.
For maintainers, instructions for crates.io publishing, engine tags, and GitHub Releases are in [RELEASING.md](RELEASING.md).

## Policy/Value Model Engine

The MCTS engine using ONNX policy/value models is available via [rshogi-dl-usi](crates/rshogi-dl-usi/README.en.md). The inference component is separated into [rshogi-dl](crates/rshogi-dl/README.en.md), and the search component into [rshogi-mcts](crates/rshogi-mcts/README.en.md). These models use a different format from NNUE models.

## Crate Layout

```
crates/
├── rshogi-core/                # Core engine library (published on crates.io)
├── rshogi-usi/                 # USI engine executable binary
├── rshogi-book/                # Opening book file loading and probing
├── rshogi-book-file/           # Partial reading, searching, extraction, and merging of large opening book files
├── rshogi-csa/                 # CSA-format game record parsing and conversion to USI
├── rshogi-csa-client/          # Client connecting a USI engine to a CSA server
├── rshogi-csa-server/          # CSA game server game logic (transport-independent core)
├── rshogi-csa-server-tcp/      # TCP version of the CSA server
├── rshogi-csa-server-workers/  # Cloudflare Workers version of the CSA server
├── rshogi-notation/             # Japanese move notation (KIF, KI2) and BOD
├── rshogi-dl/                  # Policy/value model input and ONNX inference
├── rshogi-mcts/                # MCTS search for policy/value models
├── rshogi-dl-usi/              # Policy/value model USI engine executable binary
├── tools/                      # Tools for match evaluation, training data, opening books, and benchmarking
└── xtask/                      # Per-edition builds and placement into engines/
```

## Apps Using This Engine

- [Ramu Shogi](https://ramu-shogi.sh11235.com/) - A web shogi app. You can load a local NNUE evaluation function
  to play games and analyze positions. It also includes features such as spectating CSA server games and viewing game records.

## Tournament Results

- 7th World Shogi AI Denryusen Main Tournament (2026-11): Competed as "Ramu Shogi" and finished 3rd in the Final League (10 wins, 8 losses).
  [Retrospective](https://sh11235.com/articles/denryusen7/)

## References & Influences

This project references the shogi engine [YaneuraOu](https://github.com/yaneurao/YaneuraOu) and the chess engine [Stockfish](https://github.com/official-stockfish/Stockfish).

## Sponsoring

You can support development through [GitHub Sponsors](https://github.com/sponsors/SH11235). The "レシピ" (Recipe) tier gives you access to a private
repository with NNUE training recipes and match results, and to the [sponsor experiment records](https://nnue-lab.sh11235.com/sponsor)
on NNUE Lab (training curves and match results). These materials are in Japanese.

Public sponsors, in alphabetical order: [ishidakei](https://github.com/ishidakei), [yaneurao](https://github.com/yaneurao)

## License

GPL-3.0-or-later License - See [LICENSE](LICENSE) for details.
