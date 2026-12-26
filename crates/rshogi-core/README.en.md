<!-- i18n-source: 9eda885bd5061e7856031ae03f0f82e2ee5303d5 -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-core

A shogi engine library written in Rust. It provides position representation, bitboard-based legal move generation, NNUE evaluation, Alpha-Beta search with pruning such as Null Move, Futility, and LMR, a lock-free transposition table, time management, and parallel search via Lazy SMP. For NNUE, it supports the HalfKP / HalfKA families and LayerStacks, and the default `edition-universal` selects the configuration according to the model.

## Adding as a Dependency

```toml
[dependencies]
rshogi-core = "0.11"
```

Rust 1.95 or later is required. When updating from 0.10.x, check "rshogi-core 0.11.0 / Migration for Library Users" in [CHANGELOG](https://github.com/SH11235/rshogi/blob/main/CHANGELOG.md).

## Minimal Search Example

Before searching, load an NNUE model or explicitly enable Material evaluation. The following example uses Material evaluation without any additional model files to search the standard starting position to depth 4. Evaluating with neither configured will panic.

```rust
use rshogi_core::eval::material::{self, MaterialLevel};
use rshogi_core::position::{Position, SFEN_HIRATE};
use rshogi_core::search::{LimitsType, Search, SearchInfo};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    material::set_material_level(MaterialLevel::Lv2);
    let mut pos = Position::new();
    pos.set_sfen(SFEN_HIRATE)?;

    let mut search = Search::new_with_eval_hash(16, 1);
    let mut limits = LimitsType::new();
    limits.depth = 4;
    let result = search.go(&mut pos, limits, None::<fn(&SearchInfo)>);
    println!("bestmove {}", result.best_move.to_usi());
    Ok(())
}
```

The arguments to `Search::new_with_eval_hash` are the sizes (in MB) of the transposition table and the evaluation cache. You can specify the total number of nodes across all search threads with `limits.nodes`, and a fixed thinking time (in milliseconds) with `limits.movetime`. You can change the number of search threads with `search.set_num_threads(4)`.

When search targets are specified in `limits.search_moves`, legal moves with no promotion are also included as candidates. Normalize moves to the format corresponding to the position with `Position::to_move`. When left empty, move generation for normal search is used.

## Using NNUE

Prepare models in the shared data directory outside the repository at `$SHOGI_DATA/nnue/`. When using NNUE, perform the following initialization before starting the search instead of the Material configuration in the example above.

```no_run
use rshogi_core::{eval::material, nnue};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::env::var_os("SHOGI_DATA").ok_or("SHOGI_DATA が未設定です")?;
    nnue::init_nnue(PathBuf::from(data).join("nnue/model.nnue"))?;
    material::disable_material();
    Ok(())
}
```

`init_nnue` sets the model shared within the process. If Material evaluation was enabled, disable it with `disable_material()`. Configure the model and evaluation settings before starting the search. For LayerStacks, also configure the bucket routing method matching the model and, if needed, the progress weights. See the [NNUE Support Table](https://github.com/SH11235/rshogi/blob/main/docs/nnue-supported-architectures.md) for supported formats, dimensions, and routing, and the [Build Guide](https://github.com/SH11235/rshogi/blob/main/docs/build.md) for how to choose a fixed edition.

### Loading Errors

`NNUENetwork::read` works with `Read + Seek`, and `read_leb128` for LayerStacks FT works with `Read` alone. LEB128 blocks allocate buffers based on the number of bytes actually read and validate the element count before allocating weights. In the default universal edition, uncompressed dynamic weight arrays also verify the required byte count against the remaining input length before allocation. If such input is truncated or has a mismatched element count, an `io::Error` is returned. Allocation failures for these weights and compression buffers are returned as `ErrorKind::OutOfMemory` when available. The upper limit for a compressed block is 2 GiB.

## Read-Only Positions

`position::StaticPosition` creates a read-only position with piece-count validation from SFEN or from a board, pieces in hand, and side to move. You can inspect the key, canonical SFEN, pieces on the board, pieces in hand, side to move, king squares, and whether the position is in check. Because it does not initialize full-board attack counts, NNUE piece lists, or material balance, it can be used for indexing large opening books and validating notation.

```rust
use rshogi_core::position::{StaticPosition, SFEN_HIRATE};

fn main() -> Result<(), rshogi_core::position::SfenError> {
    let diagram = StaticPosition::from_sfen(SFEN_HIRATE)?;
    let key = diagram.key();
    let position = diagram.into_position()?;
    assert_eq!(position.key(), key);
    Ok(())
}
```

`StaticPosition` does not expose APIs for making moves or evaluation, nor references to `Position`. `into_position()` fully initializes attacks, NNUE piece lists, material balance, and related state before returning a regular `Position`. `Position::set_sfen` / `set_from_parts` also construct a complete position.

## LayerStacks progress Weights

`nnue::get_layer_stack_progress_kpabs_weights()` returns an owned `ProgressKpAbsWeights`. You can pass `&weights` as `&[f32]`. Even if the weights are reconfigured or reset, previously obtained snapshots remain valid and are retained until the last owner is dropped.

The weights are applied to the search stack on creation and reset, and during search the weights held by the stack are referenced. Both the fixed-edition and runtime-dimension versions of `NNUEEvaluator` also hold the same f32 weights until reset. `refresh()` only recalculates the accumulator and does not update the weight snapshot.

The low-level APIs `NetworkLayerStacks::evaluate()` and `evaluate_with_diagnostics()`, which do not take a stack, obtain a snapshot of the global settings on each evaluation. Use `NNUEEvaluator` if you want to pin the lifetime of the weights to an evaluator.

## License and References

GPL-3.0-or-later License. This crate draws inspiration from the shogi engine [YaneuraOu](https://github.com/yaneurao/YaneuraOu) and the chess engine [Stockfish](https://github.com/official-stockfish/Stockfish).
