<!-- i18n-source: 18e57894cbfede8af62398773da3efda9a9ddfdc -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-mcts

An MCTS implementation using the `rshogi-core` board and `rshogi-dl::Evaluator`. Inference runs synchronously or across multiple slots depending on the evaluator. It can also be used with evaluators that do not have a GPU.

Create a searcher with `Search::new(Config)`. Pass the position, `History` from the starting position, evaluator, time/simulation limits, and a stop flag to `Search::run`. Upon completion, the input position and history are restored even if an inference error occurs. By default, the tree is rebuilt on each run. To carry over a subtree, call `Search::reuse_for_next_run(generation)` before each run and update the generation whenever the evaluator or inference settings change, or across game boundaries. The search limit and resulting visit count count new visits in that run. Calling `set_next_run_root_visit_limit` alongside it limits the root's completed visit count, including inherited visits, for the next run only.

Legal move logits are scaled by temperature and normalized, and moves are selected using `Q + cpuct * prior * sqrt(parent visits) / (1 + edge visits)`. Unvisited moves have a Q of 0.5, and ties preserve legal move generation order. The value is the win rate for the current side to move, and `1-value` is used when backing up to the parent.

The visit count is the number of completed simulations. By default, the root's initial evaluation is also counted as one visit. When `outgoing_visit_stats` is enabled, only results from playing a move out of a node are added to that node's visit count and win-rate sum. The new visit count reported at the root becomes the sum of new visit counts on the root's edges, and virtual visits are also included in the denominator of FPU and Q during selection. The NN evaluation count is returned separately. The best move prioritizes proven wins, avoids proven losses, and otherwise selects by visit count and then prior. At 0 visits, the first legal move is returned. Even if the root is internally a draw or a win by history, a fallback move is returned if legal moves exist. Under the try rule, the winning king move is returned.

`History` checks for fourfold repetition and perpetual check across the entire move sequence from the starting position. `twofold_repetition` restricts the range to the last 16 plies including the search root, and inspects checks from the most recent matching position up to the current position. Superior/inferior pieces-in-hand detection via `Config::hand_repetition` checks non-root nodes against the last 16 plies, including game history prior to the root. It is disabled by default. You can choose whether to use it only for the leaf value or propagate it to the parent as a proven win or loss.

With `history_window_repetition`, non-root leaves check the move count limit first, then inspect 4 to 16 plies back (including before the root) in 2-ply steps. The game outcome is finalized on the first matching position or superior/inferior pieces-in-hand comparison. Short-ply checkmate detection and df-pn proof verification use the same terminal-state check. Leaves finalized this way can also be carried over along with the subtree. In serial search, `move_path_subtree_reuse` lifts the half-capacity arena limit. Serial search allocates up to half of the normal search budget to compaction during search preparation. If compaction is aborted, the tree is discarded and a new tree is searched with the remaining time. In serial search under this mode, a tree that runs out of arena space is not carried over to the next run.

`draw_value_mode` selects how a draw is valued: fixed 0.5 (`Fixed`), by the player who played the last move (`Mover`), or by the root's turn (`Root`). Under `Mover`, a draw is not propagated to the parent as a proven result; instead, starting from the configured value for the player who caused the draw, it backs up by taking the complement at each ply. When the root itself is a fourfold repetition, the configured value for the root's turn is reported.

If the arena reaches its limit, the completed search results are returned. At the maximum depth, the already obtained static value is used, and at the total move count limit, the position is treated as a draw. Because an in-progress backend forward pass cannot be forcibly interrupted, stop responsiveness also depends on the duration of a single inference.

The `leaf_dfpn_nodes_limit` setting (default 0, disabled) specifies the number of df-pn nodes used per unexpanded leaf. Normal inference continues when the search proves that no forced mate exists at a leaf or when the node limit is reached, and the subtree carries over the verdict type as well as the budget used when the limit was reached. Because leaf df-pn runs serially during batch collection, increasing the node limit increases collection time.

For both the root and leaves, once df-pn proves checkmate, it selects attacking moves using the transposition table and verifies all legal replies by the defender through to checkmate. On each branch, it checks fourfold repetition including game history (including perpetual check), the move count limit, entering king declaration and try rules, and in-search twofold repetition and superior/inferior pieces-in-hand comparison (when each is enabled). The verification limit is 16,384 nodes at the root and 256 nodes at leaves. If branch reconstruction fails, if checkmate does not hold under the game rules, or if verification cannot finish within the node budget and deadline, MCTS search is used instead. The adopted mate move count is the longest among the verified branches.

The `leaf_mate_plies` setting (default 0, disabled) specifies the maximum number of plies to check for checkmate before inference at non-root unexpanded leaves. You can specify 1, 3, or 5. It explores the attacker's checks and all of the defender's legal replies, verifying game rules on every branch where checkmate is proven. If the attacker is in check, it searches legal counter-checks that evade the check. In positions with 1 ply remaining where the attacker is not in check, it uses `mate_1ply` based on adjacent checks, so some checkmates—such as checks from a distance—may be missed. Completed results are stored on the node, so short-ply detection is not repeated if a leaf whose inference was canceled is revisited. When leaf df-pn is also enabled, df-pn is used on leaves where short-ply detection did not find checkmate.

In 5-ply detection, for positions with at least 5 plies remaining before the move count limit, results disproven purely by board replies without depending on game history are reused via a 64-bit position key. The table has 524,288 slots, totaling 4 MiB of entries. In a shared tree, all workers use the same table on the searcher. Collisions on the same key can cause a checkmate to be missed.

The defender inspects king moves first, generating captures of the checking piece and interpositions only when needed. Moves played during mate search update the board, pieces in hand, and history required for game rules, while skipping updates to the NNUE evaluation piece list and attack maps.

To benchmark short-ply checkmate detection on CPU, run `cargo run -j 4 --release -p rshogi-mcts --example short_mate_bench`. The default input is 3 middlegame positions. Adding `-- --stdin --derived --history-window-rules --iterations 100 < /path/to/positions.sfen` also tests positions advanced by 2 to 6 legal moves from one-position-per-line SFEN input. `--history-window-rules` checks repetitions and superior/inferior pieces in hand from 4 to 16 plies back, and sets the move count limit to 100000. Derived positions retain the intermediate played moves in their history. The first move and move count of a checkmate are written to standard output, and the call count and average time are written to standard error. Measurement covers only short-ply detection and excludes MCTS and the disproof cache. Passing `--positions-only` outputs the same input positions as SFEN.

## Leaf batch

You can specify the upper limit for grouping leaves with `Config { batch_size: 16, ..Config::default() }` (1–1024).
When set to the default of 1, or if the evaluator does not declare both the input format and `encoded_batch_capacity`,
the traditional scalar loop is used. If the backend's maximum capacity is smaller, the batch size is capped to that capacity.
If constructing Rust's `Config` with all fields specified, add `batch_size: 1, max_batch_rows: 0`.

`max_batch_rows` limits input rows per inference call, including prefetch and excluding padding. Zero disables it. A positive limit requires `batch_size ≥ 2` and `prefetch_rows < max_batch_rows ≤ batch_size`. With `discard_pending_leaf_collisions` enabled, `batch_size` limits attempts and `max_batch_rows` limits input rows.

In batch mode, a single position and history are reused by undoing / truncating them for each leaf. Unfinished leaves are reserved,
tracked with an integer inflight count separate from completed visit counts. PUCT's Q uses only the average of completed visits, while the exploration term accounts for reservations via
`sqrt(parent visits + parent inflight)` and `1 + edge visits + edge inflight`.
The same unexpanded node is never reserved twice, and if reservations block all branches, the partial batch is processed immediately.
The initial evaluation of the root is performed alone. Under the default settings, a partial batch is also processed when a terminal, proven, or depth-limit leaf is encountered.

In serial search, capacity for legal move edges to be added later is also reserved. By default, nodes are expanded and backed up in selection order after all outputs have been validated.
When `immediate_known_leaves` is enabled, terminal, proven, and depth-limit leaves are applied immediately before selecting the next leaf; when `immediate_cache_hits` is enabled,
leaves that hit the NN cache are applied immediately before selecting the next leaf. If immediate application resolves the root's outcome, remaining reservations are released and the search ends.
Limits are enforced using the sum of completed and reserved visits, while only completed visits are reported in the result's visits.
With `discard_pending_leaf_collisions`, selection also descends into leaves awaiting inference and discards colliding paths. Virtual visits remain until inference for that batch completes and are also included in Q's denominator. Collisions, immediately applied known leaves, and cache hits each count as one attempt toward the collection width. Discarded collisions are not counted against the completed visit count budget.
Stop requests and time limits are checked during leaf collection and right before forward. Unstarted work has its reservations released and is discarded,
while any forward pass already started has all its outputs validated and applied upon completion. The forward pass itself is never forcibly aborted.

`batch_workspace_bytes()` returns the size in bytes of the batch workspace separate from the tree. In serial search, this includes input/output buffers, paths, legal moves, reservation metadata, and inflight arrays sized to the maximum capacity of nodes and edges. In shared search, it returns the capacity of inference buffers retained across searches. Allocator overhead and the evaluator's own batch and cache memory are excluded.

Selection order in batch mode can differ from scalar mode. Compare throughput improvements separately from search quality and playing strength.

### Shared tree search

When `Config::threads` is 2–8, each node's edges are stored in a contiguous array. Child ownership slots are stored in a separate array indexed in parallel with the edges and allocated when the first child is created. This array is also counted toward the shared tree's memory limit. Workers borrow the tree only during search. When reusing the tree, the search entry point verifies the starting position, move sequence, and generation, reparents the selected child as the new root, and carries over visit statistics and proofs. For checks against explicitly specified `reuse_subtree_max_nodes` and `batch_tree_percent`, candidate nodes are counted up to the required threshold.

Trees that are no longer needed are handed off to a deallocation thread. `Search::clear_shared_tree()` and dropping the searcher use the same reclamation path. After an inference error or stop, completed statistics are preserved; on a panic in a search worker or progress callback, the tree is discarded after threads join. If recreating multiple searchers sequentially to share the same reclamation target, pass the same `SharedTreeMemory` to `Search::new_with_shared_tree_memory`. After dropping the searcher, you can wait for reclamation to finish with `SharedTreeMemory::drain()`. Passing the last handle to `shutdown()` closes the queue and waits for the deallocation thread to exit.

In shared search, `tree_memory_mb` is the upper limit (in MiB) on nodes and edges combined across active trees and trees pending deallocation. A value of 0 uses half of installed memory, or half of the detected Linux cgroup limit if smaller, falling back to 4096 MiB if the memory size cannot be determined. In serial search, it specifies the arena capacity, where 0 means 4096 MiB. On a move where the shared tree reaches its limit, expansion stops and the completed search result is returned. You can inspect the stop reason, allocated bytes, and pending reclamation via `SearchResult::shared_memory_limit` and `Search::shared_tree_memory_stats()`. In serial search, `memory_full` and `hashfull` report the arena state.

### Fixed-visit benchmark without GPU

`dl_search_bench` benchmarks DL USI search with a fixed visit count or external stop. `default` uses the default USI search settings, while `dual-slot-batch` uses a batch size of 128, 2 inference slots, a 951 MiB FullPolicy cache, and 5-ply checkmate detection at leaves. Root df-pn and output formatting on the USI side are excluded from the measurement.

```sh
CARGO_TARGET_DIR=target/dl-search-profiling \
RUSTFLAGS="-C target-cpu=native -C force-frame-pointers=yes" \
cargo build -j 4 --profile production-profiling -p rshogi-mcts --example dl_search_bench --features onnx

bench=target/dl-search-profiling/production-profiling/examples/dl_search_bench
"$bench" default 2048
"$bench" dual-slot-batch 12000 2
"$bench" dual-slot-batch 8000 3 middle --threads 2 --worker-batches 1 --delay-ms 3
"$bench" dual-slot-batch 12000 2 --positions /path/to/positions.sfen
"$bench" dual-slot-batch 10000000 1 --positions /path/to/positions.sfen --threads 2 --slots 4 \
  --delay-ms 8 --stop-ms 2000 --progress-ms 100
ORT_DYLIB_PATH=/path/to/libonnxruntime.so \
  "$bench" dual-slot-batch 1024 1 --positions /path/to/positions.sfen --model /path/to/model.onnx
perf record -e cycles:u -g -o target/dl-search-profiling/perf.data -- "$bench" dual-slot-batch 50000 3
perf report --stdio -i target/dl-search-profiling/perf.data
```

The arguments are preset, visit limit, and repetitions per position, in that order. After those, you can specify a built-in position name (`hirate`, `middle`, `tactical`, `drops`) or a file with one SFEN per line via `--positions`. Omitting `--model` returns deterministic values and logits derived from the basic input. `--model` uses CPU ONNX Runtime and also runs inference, output validation, and copying. This option requires `--features onnx` at build time.

Before benchmarking each position, 1 visit is run to prepare the workspace. Because the tree is recreated each time while the cache is kept across the process, compare runs with the same position order and repetition count. `--threads` sets the number of search workers, `--worker-batches` sets the number of batches per worker in shared-tree mode (1–2, default 2), `--slots` sets the number of inference slots, `--cache-mib` sets the cache limit, and `--prefetch-rows` sets the number of rows per batch reserved for prefetching in shared-tree mode (default 0). `--delay-ms` is the duration of a single simulated inference call, including the time spent generating predicted values (if generation exceeds this duration, no additional wait is added). `--stop-ms` requests a stop after the specified duration and reports the time until search returns in `stop_ms`. `--progress-ms` sets the interval for generating the principal variation during search.
`visits/s` includes inference wait time and teardown. On Linux, `process_cpu_us/visit` measures CPU time across all threads, including search and inference. Collision counts, lock wait counts, and total lock wait time appear on the same line, while in shared-tree mode the `handoff` line reports the average per-batch submission wait time and the time from completion notification to collection. On the same line, `max_pending_leaves` is the maximum number of unapplied leaves requiring inference, including those currently being collected, and `prefetched_rows` is the number of prefetch rows added to inference. To measure this, the benchmark updates a shared counter for every leaf. `cache_hits`, `nn_rows`, and `nn_batches` show cache usage, the number of rows sent to the backend, and the number of backend calls. `--tree-mib` specifies the tree capacity; in shared search, the `shared_tree` line reports active and pending-reclamation bytes, the oldest pending reclamation age, and whether search stopped due to the limit. The best move, win rate bit pattern, PV, and full root visit distribution appear on the `result` line.

Serial batch search allocates capacity for visit reservations and blocked flags up to the tree limit when creating the workspace.
In both synchronous batch mode and multi-slot inference mode, only the ranges of nodes and edges actually added are initialized incrementally.
`batch_workspace_bytes()` includes the reserved capacity.
