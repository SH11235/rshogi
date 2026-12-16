<!-- i18n-source: 04cb61f6d9e838387b2d328e3cc2c119b1af3497 -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi tools

A suite of tools for shogi engine match evaluation, training data generation and processing, performance measurement, and opening book curation.

| What you want to do | Entry point |
|---|---|
| Import exports with records from study notes into the ledger and trees for registration | [book_mine master app-import](docs/book_mine.md#master-app-import-で研究ノートの読みを取り込む) |
| Find segments where one side is unlikely to deviate from the main line from the gap between the top two moves in the ledger (with a scan limit) | [book_mine master one-way](docs/book_mine.md#master-one-way-台帳から一本道の区間を探す) |
| List candidate moves close in value to the tree's main line sorted by reach weight, and emit a re-search queue specifying candidates for both sides. At positions where only some of the opponent's replies were traversed, inherit the remaining weight onto the untraversed children | [book_mine master close-alternatives](docs/book_mine.md#master-close-alternatives-木の-main-に値が近い候補手を探す) |
| Rescore or preprocess training data with native NNUE `--fv-scale` and bucket routing | [rescore_psv](docs/rescore_psv.md) / [preprocess_psv](docs/preprocess_psv.md) |
| Output a mask and leaf positions for training rows whose position changed in qsearch | [preprocess_psv](docs/preprocess_psv.md) |
| Generate and process training data | [gensfen](docs/gensfen.md) / [How to choose data processing tools](docs/pack_tools.md) |
| Resume from a game record and play one game | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| Compare engines via matches | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| Call the tools from a GUI or script (argument definitions, argument-only validation, progress, and stop requests via JSON and files) | [Calling the tools from other programs](docs/job-interface.md) |
| Verify search result agreement (use `--strict` to check nodes, score, PV, bestmove, incomplete runs, and missing entries) | [compare_nodes](docs/compare_nodes.md) |
| Measure search speed and DL inference rows | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| Measure DL policy and value agreement rates, and check overlap with training PSVs | [dl_accuracy (specifying ONNX Runtime and usage examples)](docs/dl_accuracy.md) |
| Tune search constants with SPSA (including `--remote-worker` to delegate games to workers across multiple machines, and `--verify-resume` to verify a copied run-dir) | [spsa](docs/spsa.md) / [Runbook](docs/spsa_runbook.md) |
| Aggregate book exits from self-play (sente/gote swapped pairs, or single games with `--unpaired`) and positions where the non-winning side gained an advantage mid-game (`--chance-cp`) with counts and a small sample of IDs, and emit tree queue lines plus update lines for missing sequences in existing trees | [book_mine tree seeds](docs/book_mine.md#tree-seeds-自己対局から次に読む根を作る) |
| Search trees in parallel while sharing a ledger (skip full search on positions where a short search shows a clear gap with `--skip-gap`; exclude ledger rows whose short-search marker mismatches on condition and tag; specify worker search thread count with `--threads`; extend beyond the depth limit from the top move with `opts.extend` and re-extend via FORCE up to `opts.extend_rounds` times; run additional search only along the propagated line with `opts.settle_rounds` (speculative search stops once settle starts); share all search conditions with their original settings while allowing per-tree `opts.multipv` / `opts.nodes` and `require_condition`; live batch append to the ledger while running (with a validation memory cap; counts and excludes malformed rows and subsequent value conflicts, and propagates speculative markers onto existing matching rows; `--imported-journal` writes imported rows to a separate file from rows searched by the engine); export requested positions that have no search results yet (`--pending-secs`); optional compute-capped speculative search; `--speculate-at` to speculatively search children of intermediate top moves from in-progress positions; `--speculate-priority` to dispatch that speculative search first for higher-priority trees; with stop statistics) | [book_mine tree serve](docs/book_mine.md#常駐) |
| Import search records from other ledgers (multiple ledgers in one pass, resume from previous offsets with `--offsets`, exclude specified readings with `--exclude-readings`) | [book_mine tree import-journal](docs/book_mine.md#別の台帳の読みの取り込み) |
| Build trees from the ledger alone before queueing, and count positions already buildable from the ledger versus positions to search next (per worker machine condition with `--fingerprint`) | [book_mine tree estimate](docs/book_mine.md#tree-estimate-積む前に台帳から組める局面と次に読む局面を数える) |
| Inspect remaining work across multiple machines, search capacity before a deadline, and the value and duplication of unstarted trees, and output rescoring of incomplete trees (`--rerank-table` / `--rerank-out`, aligns trees sharing a queued entry's `group` to the minimum priority, also scores new `--add` trees on the same scale and writes them to `<prefix>_rerank-add.jsonl`, requires a walk table for each target own, sequentially reads source data up to 16 times per tier, update lines cannot be combined with hold or plan outputs, `--rerank-tiers` applies a tier table by id, category, and current priority to determine priority and group, does not release hold on trees that have a renamed moved copy with the same root and same own), NOT_READY continuation candidates (`--not-ready-out` / `--not-ready-table`, excludes recently sent IDs via `--not-ready-sent`, errors before output if a combination produces the same ID in both the plan and continuations), per-tree cumulative bands with queued entries replaced by outgoing lines including NOT_READY continuations (`--band-per-tree`), per-group deadline completion forecast table (`--group-table`), and hold candidates plus plans for moves, new additions, and sequence appends (`<prefix>_plan.tsv` and per-machine JSONL, machine fit is judged by priority-band volume, move destinations are capped by overall machine ratio `--move-max-ratio` and band completion time `--move-band-factor` (enabled by default), machines without progress records count queued trees as unstarted, per-band completion times in `<prefix>_bands.tsv`, `--balance-priority`/`--balance-hours` to even out skew in urgent bands) (moves sequence appends sent to the source machine along with the tree; marks only own stop positions with determined weights as reach-low) | [book_mine tree queue-review](docs/book_mine.md#tree-queue-review-台ごとの残りと未着手の木を点検する) |
| Borrow an external opening book tree and evaluate it with your own search (single-move exits and verification points connect into children for search; main is chosen using values re-propagated across all source data, and nodes are aligned to the post-transposition best move; exit searches returning to incomplete positions are also held back from registration) | [book_mine borrow](docs/book_mine.md#borrow-大きい定跡の木を借りる) |
| Verify tree search results against the ledger and register them into the source data with value provenance including transpositions (works while serve is running; trees with mixed search conditions record `cond` per move; `--skip-keys <FILE>` to exclude positions; `--auto-skip-flip <OUT>` to independently find positions to exclude for each tree blocked by flipped-key transpositions (`--auto-skip-flip-jobs <N>`, default 4), narrow any remaining issues (blocked by combinations of trees) in parallel across positions from all trees (running ddmin on tree combinations and positions only when that fails), and append them; `--replace-curated` to also replace main on curated positions; options to keep moves expanded further within the tree (`--bench-expanded`) or directly searched moves and moves whose continuation cannot be verified (`--bench-single`) as bench even when the gap is at least `--alt-gap`; unpromoted moves of promotable bishops, rooks, and pawns are moved from main/alt to record and excluded from tree moves; attach traversal weights from `--walk-table`, lower bound `--single-min-weight`, and per-weight-band priority `--single-priority-band` to `--single-enqueue-out` lines) | [book_mine tree register](docs/book_mine.md#定跡の元データへの登録) |
| Collect completed tree outputs under a root directory, output a classified table of registered, incomplete, ID-prefix, tier-0-only, trees containing excluded readings themselves (exact match on key, nodes, and sec), and duplicates with identical content to registered trees or earlier candidates, and emit the remainder as a list to pass to `tree register` | [book_mine tree inventory](docs/book_mine.md#tree-inventory-登録していない読み終わった木の一覧) |
| Inspect differences between extended lines and post-propagation best moves in completed trees, as well as the best sequence from played moves | [book_mine tree lines](docs/book_mine.md#tree-lines-延長線と実戦手の打ち切り理由) |
| Quickly verify that book_mine move generation and position updates work on a target machine before distribution (detects builds compiled with instructions unsupported by that CPU) | [book_mine self-check](docs/book_mine.md#self-check) |
| Before deployment, count book positions where the engine's book options never fire the book, and book moves that may be chosen even when they return to a previous position | [book_option_check](docs/book_option_check.md) |
| Display progress across multiple serve instances, single-engine NPS and aggregate NPS across all workers, NOT_READY completion counts, depth by generation, remaining work based on deduplicated DONE actuals by sente/gote, and time until idle | [book_mine tree status](docs/book_mine.md#tree-status-複数の台の進みと-idle-までの時間) |
| Validate the 13-column opening book source data, search conditions, value provenance, schema vocabulary, legal moves, and ensure main/alt contain no unpromoted moves of promotable bishops, rooks, or pawns | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| Add or replace rows in the source data (supports full-column replacement of curated rows and `--line` to create fixed main moves from a move sequence) | [book_mine master add](docs/book_mine.md#master-add-元データへの行の追加と置換) |
| Classify early-opening main replacements into hold or replace by continuation length, giving priority to holding specified keys (`--continuation`, `--hold-keys`, `--deep-opp-freq`, `--deep-min-games`). Outputs a list of cutoff positions where held branches lack continuation (`--cuts-out`) and tree queue lines rooted at them (`--cuts-enqueue-out`, excluding existing queue entries with `--cuts-exclude-queue`) | [book_mine master hold-early](docs/book_mine.md#master-hold-early-序盤の-main-の替わりを保留に戻す) |
| Generate addition/update candidates and a report from search logs based on average gap from the top score (`--alt-gap` sets the score gap for alternative moves; appends notes to modified existing rows) | [book_mine master add-reads](docs/book_mine.md#master-add-reads-読みから追加候補を作る) |
| Export opening books, presets, and condition/search-depth annotations from source data (runs source-data position validation and tree ledger parsing/verification in parallel, restoring existing outputs on failure) | [book_mine master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し) |
| Validate opening book source data (specify position-validation thread count with `RAYON_NUM_THREADS`) | [book_mine master validate](docs/book_mine.md#master-validate-元データの全件検査) |
| Combine source data and DONE trees along lines of interest to build an opening book with propagated scores for the viewer | [book_mine master line-db](docs/book_mine.md#master-line-db-注目の線を辿る定跡) |
| Traverse our best moves and opponent replies whose target has a book move from an opening book sorted by SFEN without move count, and export lines reaching exits at or above a specified score as branching UTF-8 KIF. Specify `--include-unexpanded-replies` to also include unexpanded opponent replies | [book_mine master kif-tree](docs/book_mine.md#master-kif-tree-で出口を絞った変化つき-kif-を書き出す) |
| Extract an opening book tree for import into study notes as JSON with candidate moves, evaluation scores, conditions, and provenance, excluding transpositions and cycles | [book_mine master slice](docs/book_mine.md#master-slice-で注目の線を-json-に書き出す) |
| Show position and move differences between two opening books | [book_mine master diff](docs/book_mine.md#master-diff-2-つの定跡の差分) |
| Validate exported opening books and presets | [book_mine master check](docs/book_mine.md#master-check-書き出した定跡とプリセットの検査) |
| `--bridge-enqueue-out` to sort propagation-break positions by weight and emit a queue deduplicated against existing trees, main replacement, demotion of poor alt moves to bench while protecting former main and curated entries, and revival of bench entries whose score exceeds `--bad-eval` and whose gap from the reference is below `--demote-line` (default 100) (`--apply`, `--replace-curated`, `--demote-alts`, `--revive-bench`; demotion/revival uses `--demote-line 100`, audit/main replacement uses `--line 40`; `--opp-records` also uses opponent record moves and `--opp-bench` also uses opponent bench moves in propagation, without adding edges to flipped positions; unpromoted moves of promotable bishops, rooks, and pawns are moved from main/alt to record and never revived from bench; attach traversal weights from `--walk-table`, lower bound `--single-min-weight`, and per-weight-band priority `--single-priority-band` to `--single-enqueue-out` lines) | [book_mine master audit](docs/book_mine.md#master-audit-定跡の元データの点検) |
| Traverse assuming we play main (and alt with `--own-alts`) while the opponent plays by strong-game frequency or moves from a large opening book, outputting positions where we begin searching and their weights (`--opp-records` adds columns for game counts, score, and W-D-L records of strong games reaching each stop position as well as 10 and 20 plies earlier) | [book_mine master walk](docs/book_mine.md#master-walk-自分が読み始める局面と重み) |
| Pit our main moves against the best moves and moves within a specified score gap of an external opening book, listing out-of-book positions, value provenance, external book continuations, and strong-game counts and scores | [book_mine master compare](docs/book_mine.md#master-compare-自前の定跡と外部定跡の突き合わせ) |
| Inspect book gaps along games and queue coverage, and emit trees bridging gaps or paving game lines on both sides with per-game priorities | [book_mine master game-gaps](docs/book_mine.md#master-game-gaps-対局の手順と元データの抜け) |
| Cross-check collapses in lost games against post-propagation scores of played moves, and emit trees bridging gaps up to the collapse | [book_mine master game-pave](docs/book_mine.md#master-game-pave-負けた局の崩れまでを定跡につなぐ) |
| Alternate traversing sente and gote main moves from the starting position or after a specified move sequence, outputting the cutoff position and reason, an own=bw tree line, and a KIF with propagated scores. Cycle detection also includes positions along the specified move sequence | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| Combine walk stop positions, propagation breaks, and book-reentry move tables, output a table and Markdown report classifying book exits as promising, needing patching, shallow, or weak provenance, and turn exits other than good into a tree plan (if a line continues to an unresolved leaf with no source-data row, use that leaf as the root; when shifting the root, match both the exit and the continuation endpoint against queued trees; in all sections, position numbering is the move number of the next move to be played in that position, odd for sente's turn and even for gote's turn; tables include position side-to-move `turn` and `move_number` columns and error on parity mismatch; sequence matching and per-exit actions appear in the `path` and `enqueue` columns; `--exclude-through` excludes exits passing through specified positions from the enqueue payload) | [book_mine master exit-report](docs/book_mine.md#master-exit-report-版ごとの出口の報告) |
| For each opening candidate, traverse by playing a designated move instead of main at a specified position on RAMU's turn, outputting a comparison table and Markdown report of exit scores, confidence, strong-game results, weight passing through dangerous positions, and opponent moves after the branch (position numbering in the report is the move number of the next move to be played in that position) | [book_mine master opening-report](docs/book_mine.md#master-opening-report-戦型の候補を比べる表) |
| Using the same traversal as walk, compare propagated main scores against an external opening book at positions on RAMU's turn, outputting a table and Markdown report of disagreeing positions plus tree queue lines rooted where the opening book ends (with queued-tree matching) | [book_mine master opp-book-diff](docs/book_mine.md#master-opp-book-diff-外部定跡と食い違う局面) |
| Classify book exits reachable when we play main and the opponent plays main or alt using per-layer external sorting and reached-key merging, deduplicate against existing trees, and emit a queue | [book_mine master exits](docs/book_mine.md#master-exits-元データを辿って出口を列挙する) |
| Shrink the Threat width to create a speed-test net | [resize_nnue_threat](docs/resize_nnue_threat.md) |
| Reorder the FT and L1 columns of LayerStacks | [permute_nnue_ft](docs/permute_nnue_ft.md) |
| Find other tools | [Complete tool reference by purpose](docs/tools-reference.md) |

For the startup parallel-processing thread limit and timing logs of `tree serve`, see [Daemon mode](docs/book_mine.md#常駐).

`master audit --opp-joins` includes in propagation any opponent legal moves that directly reach a position in the source data whose target score is known. See [Opponent transposing moves in audit](docs/book_mine.md#相手の合流手) for details.

`master audit --deep-plies N` (N >= 1) also targets gaps below the threshold if source-data main lines continue for at least N plies after both moves. When no direct key exists, continuation is also traced via the flipped key.
`--switch-rule propagated` in `master audit` and `tree register` ignores the threshold: if both main and the top-ranked score come from child positions, it replaces main even on a 1-point difference; if either comes from a direct search, it does not replace main and instead emits a tree line extending that move to `--single-enqueue-out` (excluding already-queued trees with `--exclude-queue`).
`master cycles` and `master rejoin` support `--direct-lookup`, which propagates scores assuming the opening book is queried only by direct key during games (without looking up sente/gote-flipped position entries) and does not stop at positions transposed via flipped keys. The count of unverified positions is written to stderr, and the list to `--direct-lookup-table <PATH>`.

For weights (`--opp-freq`) in `master audit` and `master rejoin`, `--opp-book <PATH>` falls back to moves from a large opening book for positions with insufficient game counts and for the share going to low-count moves (the same allocation as `master walk --opp-book`).
Passing a frequency opening book via `--deep-opp-freq <PATH>` to `master audit` and `master hold-early` traverses all opponent replies with at least `--deep-min-games <N>` (default 3) games in addition to the opponent's main move, judging by the shortest continuation length. Moves below the lower bound are filtered out when loading the frequency opening book. In audit, `--deep-plies` is required, and explicitly specifying `--deep-min-games` requires a frequency opening book.

Revival of bench entries is performed by `tree register` (applying source protection for the bench entry itself) and `master audit --revive-bench`, and is not performed by `borrow value`. On export, bench entries are kept in the DB at -30000 just like record entries and excluded from presets.

Features, move labels, and the shared ONNX inference API use [rshogi-dl](../rshogi-dl/README.en.md). Existing tools' cp output is unchanged. For using the MCTS engine as an external USI engine, see [rshogi-dl-usi](../rshogi-dl-usi/README.en.md).

## Build and Run

Run these commands from the repository root. For the required Rust environment, see [Build Instructions](../../docs/build.en.md).
The examples below are for Bash / Git Bash. For native Windows engine executables, append `.exe`.

```bash
cargo build --release -p tools --bin shuffle_psv
cargo run --release -p tools --bin shuffle_psv -- --help
```

Usually, select only the binaries you need with `--bin`. `kifu_player` and `dlshogi-onnx` are
enabled by default. For the 4 tools that use basic plane / token models, see
[ONNX Model Inputs](docs/onnx-models.md). To exclude TUI and ONNX dependencies, add
`--no-default-features --features nnue-arch` to the build arguments.
`prepack_nnue` requires an additional `--features prepacked-nnue`.
The default `nnue-arch` includes the generic implementation and static implementations for 1536x15x32, 1536x15x64, and 2304x15x64 with 5 FT variants,
and loads the corresponding unextended LayerStacks statically. PSQT, Threat, effect bucket,
`ls_bucket=` specifications, other dimensions, prepacked models, and architecture overrides use the generic implementation.
Other dimensions can also be loaded statically by adding `--features layerstacks-<size>`. The middle number of `<size>`
excludes the shortcut. For the mapping to actual dimensions, see [NNUE Supported Architectures](../../docs/nnue-supported-architectures.en.md#layerstacks).
NativeBackend in gensfen and rescore_psv outputs
`NNUE LayerStack implementation=static|dynamic` to the load log.
For a faster build containing only a single NNUE configuration (tools such as `rescore_psv` and `gensfen` that directly invoke rshogi-core NNUE evaluation and search),
see [Single-Configuration Build for rescore_psv](docs/rescore_psv.md#単一構成の-build).
`--dlshogi-onnx-model` in `rescore_psv` accepts models in the basic plane format and `stm-tokens-v1`.
For supported EPs and input/output contracts, see [rescore_psv](docs/rescore_psv.md#stm-tokens-v1-モデル).
On `info string Error:` from an external USI engine, processing stops and invalid evaluation scores are not saved.
`expand_psv_from_policy` supports policy inputs in the basic plane format, `stm-tokens-v1`, and the extended plane format (AobaZero).
For supported EPs and input/output contracts, see [expand_psv_from_policy](docs/expand_psv_from_policy.md).
Diagnostic tools that read static LayerStacks directly (`bench_nnue_eval` / `eval_sfens` / `nnue_saturation` /
`verify_nnue_accumulator`) require the `layerstack-arch` feature of tools (included in `nnue-arch`).
Specify the size matching the model being diagnosed. Because the middle number in the feature name excludes the shortcut,
use `layerstacks-1024x15x64` for a model with actual dimensions of 1024×16×64.
For the size mapping, see [NNUE Supported Architectures](../../docs/nnue-supported-architectures.en.md#layerstacks).

[`eval_sfens`](docs/eval_sfens.md), [`nnue_saturation`](docs/nnue_saturation.md), and
[`bench_nnue_eval`](docs/bench_nnue_eval.md) automatically select the routing when `ls_bucket=` is present in the network.
LayerStacks supports up to 64 buckets (up to 32 with PSQT), and `ls_bucket=` supports up to 3 axes.
[`nnue_saturation`](docs/nnue_saturation.md) uses the network's QA (127 or 255) to determine FT factor saturation.
In L1 diagnostics of `eval_sfens` and dense-part measurements of `bench_nnue_eval`, L1 inputs are generated using the network's QA and Threat settings.
Native tools such as `gensfen` also automatically select the header spec.
For option specifications of each tool, see [LayerStacks Routing Reference](docs/nnue-routing.md).
When verifying LayerStacks-DenseConcat, use the
[dedicated `eval_sfens` edition](docs/eval_sfens.md#layerstacks-denseconcat) that matches the FT width and Threat width.

## Quick Start

Place training data, NNUE models, and progress coefficients in a shared root outside the repository,
and set the `SHOGI_DATA` environment variable to point to it. Prepare the input files below in advance.
Using a distinct output name for each run preserves previous results.

### Generating and Shuffling Training Data

With [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md), you can generate HCPE3 training data from MCTS self-play using an NNUE or ONNX model. Legal move priors can be uniform or derived from child-position NNUE evaluations or quiescence search values (`--prior`). Statistics of root candidates can be output to JSON Lines, and policy target visit counts can be adjusted according to forced search and prior boosting. Dirichlet noise can also be specified for root priors. Node limits can be set separately for leaf and root df-pn, and both accept checkmates with defensive branches. LayerStacks NNUE models can use the `ls_bucket` setting in the header.
Specifying `--onnx` generates games one game at a time using a DL model's policy and value.
With [select_disagreement_starts](docs/select_disagreement_starts.md), you can exclude checkmate labels, select starting positions with large disagreements within the DL evaluation range, and pass them via `--startpos-file`. During generation, you can also specify a resignation threshold and continuation games for auditing.
With [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md), you can create DL training rows with visit counts from HCPE3. `--skip-invalid-games` excludes games containing illegal moves or other errors. `--value-eval-weight` blends game outcomes with position evaluations. You can also specify exclusions for repetitions, trailing checkmate evaluations, and games ending at the maximum move count.

With [psv_to_dl_rows](docs/psv_to_dl_rows.md), you can read shuffled PSV files directly as DL training rows, with optional ONNX policy labeling and HCPE3 export. Set GPU memory limits as needed. Both single-label and dual-label modes can be specified, and resuming seeks to the specified row.
With [psv_to_hcpe3_policy](docs/psv_to_hcpe3_policy.md), you can add an ONNX model's policy over legal moves to PSV rows and write HCPE3 for DL training. You can select the model by PSV padding or entering-king category.
[hcpe3_fit_eval_scale](docs/hcpe3_fit_eval_scale.md) estimates the evaluation score scale for each original input file. The output `inverse_a` can be used for `--value-eval-scale` in row conversion or `--eval-scale` in relabeling.
[relabel_hcpe3](docs/relabel_hcpe3.md) blends an ONNX model's policy and win probability into the visit distribution and per-move evaluation scores of HCPE3.
With `--conflict-rates` in [hcpe3_duplicate_stats](docs/hcpe3_duplicate_stats.md), you can output within-series and within-move-count-band conflict rates. By default, it aggregates the duplication rate of identical positions and training label disagreements in HCPE3 training rows.

```bash
# Replace model.bin with the evaluation function to use.
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"
cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

`gensfen` prints the number of positions upon completion and saves the PSV and result JSONL to the specified destination.
With the `search-tree-sample` feature, positions inside the search tree can also be sampled into a separate PSV.
Sampled positions can be rescored and expanded while preserving their markers.
[rescore_psv](docs/rescore_psv.md) verifies existing output when resuming append mode across all PSVs with ONNX. In the basic plane format, it also reads value-only ONNX models (without `output_policy`).
[psv_entered](docs/psv_entered.md) is used for extracting entering-king rows, creating dual-label PSVs, replacing entering-king base scores, and replacing single-label scores via `merge-score`.
[expand_psv_from_policy](docs/expand_psv_from_policy.md) carries parent markers over to expanded positions as well.
For models that require LayerStacks routing or progress coefficients,
specify them according to [Startup Configuration Requirements](docs/nnue-routing.md#起動時の設定条件).
Chunking in `shuffle_psv` avoids holding all records in memory at once. For memory, temporary disk space, and
interruption handling, see [shuffle_psv](docs/shuffle_psv.md); for generation draining and resuming, see
[gensfen](docs/gensfen.md). Training itself is performed by an external trainer.
If you use [bullet-shogi](https://github.com/SH11235/bullet-shogi/tree/shogi-support), refer to its documentation for training instructions.

### Two-Engine Match and Aggregation

Prepare USI engines whose initial setup, such as evaluation functions, is already complete.
For an example of comparing models with the same binary, see [tournament](docs/tournament.md).

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"
cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

`--games 10` means 10 games per direction, so this example plays 20 games in total while swapping sente and gote.
To compare engines using a set of starting positions, add `--startpos-file`.
For NPS-based scaling of Fischer clocks (`--nps-scaling`) and Linux NUMA pinning (`--cpu-affinity numa`),
see [Clock Scaling and CPU Allocation in tournament](docs/tournament.md#機械の速さによる時計の補正---nps-scaling).
Per-engine pondering can be specified with `--ponder 0:true 1:false`.
On a ponder hit, it checks that the first move of the PV matches bestmove before adopting the evaluation score, and inspects the strict main PV separately.
For details, see [Ponder Settings and CPU Allocation](docs/tournament.md#相手手番の思考ponder).
When running matches with 3 or more engines, each worker keeps at most 2 resident engines by default.
To change this, use [`--max-live-engines-per-worker`](docs/tournament.md#エンジンの常駐数とメモリ).
For stopping, dynamic game-count changes, and SPRT, see [tournament](docs/tournament.md);
for memory page types used at engine startup and handling of incomplete game inputs, see [analyze_selfplay](docs/analyze_selfplay.md).
`engine_init.jsonl` also records startup and initialization failures, with `null` as the PID when a process could not be spawned.
`tournament` retries `info string Error:` received during a game or `new_game` as a game error.
If this notice is received during startup or initialization, the tournament stops.
A run is marked invalid if an abnormal engine exit or a forced termination after the shutdown timeout is detected when a normal game worker finishes.

### Verifying Search Behavior

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

This runs a short search using material evaluation, prints NPS to the console, and saves JSON to `benchmark_results/`.
For performance comparisons using NNUE, explicitly specify `--nnue-file` and any required routing,
and align the conditions in [benchmark](docs/benchmark.md) or [search_only_ab](docs/search_only_ab.md) when measuring.

## Common Notes and Related Documentation

- You can check all options for each CLI with `cargo run --release -p tools --bin <name> -- --help`.
- Shared input file collection returns an error instead of silently excluding unreadable directories.
- Input/output protection, overwrite, and resume contracts differ by tool. Check the output description in each doc.
- [prep_hcpe](docs/prep_hcpe.md) switches its shuffle method according to the memory budget and displays an estimated usage at startup.
- [HCPE 38-byte format and padding](docs/hcpe-format.md), [LayerStacks routing and progress coefficients](docs/nnue-routing.md).
- CSA client logs are aggregated per single game. Games without a decided result are excluded from win/loss aggregation and training data extraction, and are not included in SPRT.
  See [Analysis](docs/analyze_selfplay.md) and [KIF Conversion](docs/jsonl_to_kif.md) for details.
- [jsonl_to_kif](docs/jsonl_to_kif.md) uses the player labels in meta and outputs KIF reflecting sente/gote swaps.
- Floodgate HTTPS fetching uses the OS certificate store. Install `ca-certificates` in minimal Linux containers.
  The cryptographic provider is `ring`, and building requires a C compiler (CMake / NASM are not required).
- [Command Examples](examples/README.md), [Training Data Addition Pipeline](docs/training_data_pipeline.md).
- The CSA connection client is a separate crate. See [csa_client Instructions](../rshogi-csa-client/examples/README.md).

`master rejoin` can use the same opponent moves and propagation as inspection with `--opp-records --opp-bench --bridge-replies`. Breaks in `master exit-report` evaluate weights and targets only for pairs where the walk's RAMU side matches the position's turn. Book exits in the tree that reach the target are classified into promising and unresolved by following single-path lines in the source data. `--own-alts` reports own alternative moves including positions where the walk stops, and queues roots where the opponent has a legal move immediately after playing the move and an unresolved alt exists on a non-excluded path.

For main changes between source data, reaching sequences, and reply continuation rates, see [book_mine master main-changes](docs/book_mine.md#master-main-changes-元データの-main-の変更); for fixing the ledger range, see `--journal-limit` in [master export](docs/book_mine.md#master-export-定跡プリセット注釈の書き出し).
