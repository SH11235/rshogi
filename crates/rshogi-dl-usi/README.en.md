<!-- i18n-source: e2b02b73c932c22b1900dfbda75346db1e659338 -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-dl-usi

An MCTS USI engine using a policy/value model. It requires an ONNX model in the basic, `stm-tokens-v1`, or `stm-tokens-v2-*` format, and a shared library compatible with ONNX Runtime API 24. No model is bundled.

```bash
cargo build --release -p rshogi-dl-usi --features onnx
export ORT_DYLIB_PATH=/path/to/libonnxruntime.so
target/release/rshogi-dl-usi
```

The comparison feature that switches the policy output finiteness check to a non-short-circuiting scan is
`--features onnx,policy-validation-reduction`. It is disabled by default, and the rejection criteria for NaN and infinity do not change.

To receive CUDA inference results in pinned host memory, specify `--features onnx,cuda-pinned-output`. It is disabled by default.

To use a dedicated single-position session for CUDA inference with basic plane input, specify `--features onnx,cuda-basic-single-row-session`. When `DNN_Batch_Size` is set to 2 or higher, the model is loaded a second time during initialization. This affects startup time and memory usage.

The default global allocator is [mimalloc](https://github.com/microsoft/mimalloc). Because `libmimalloc-sys` builds C source code, a C compiler is required. To compare with the system allocator, build with `--no-default-features --features onnx`.

On Windows, use `onnxruntime.dll` as the shared library and the executable with the `.exe` extension. Also place any required CUDA / cuDNN or other dependent libraries according to the runtime specifications.

Example configuration after startup:

```text
usi
setoption name DNN_Model value /path/to/model.onnx
setoption name Device value 0
isready
position startpos moves 7g7f
go nodes 128
```

`DNN_Model` specifies a model where input1 has 62 channels, input2 has 57 channels, policy has 2187 logits, and value is the sigmoid-applied expected score for the side to move. Unsupported shapes or non-finite outputs result in an error.

| Option | Default | Description |
|---|---|---|
| DNN_Model | model.onnx | Path to the ONNX model. Relative paths are resolved against the process's working directory |
| Device | 0 | CUDA device id. -1 for CPU. With `GpuProvider=DirectML`, the DXGI adapter index |
| CudaTF32 | true | Set to false to disable CUDA TF32. true keeps the runtime's default setting. Ignored on CPU |
| TensorRT | false | Run the model in FP16 with NVIDIA TensorRT (supports both token input and basic format input) |
| TensorRTGraph | false | Run full batches with CUDA Graph for basic format (float / u8) and token format. For CUDA 12 on Linux and Windows |
| TensorRTCacheDir | Empty | Cache directory for TensorRT engines |
| NNCacheMiB | 0 | Upper limit in MiB for the raw policy/value cache. 0 disables it; maximum 1024 |
| DNN_Batch_Size | 1 | Maximum number of leaves grouped into a single inference call. With `DiscardPendingLeafCollisions=true`, the maximum number of collection attempts. 1–256. 1 uses scalar search |
| MaxBatchRows | 0 | Maximum input rows per call including prefetch and excluding padding. 0 disables the limit. When enabled, requires `DNN_Batch_Size ≥ 2`, `PrefetchRows < MaxBatchRows ≤ DNN_Batch_Size` |
| InferenceSlots | 1 | Number of inference slots. 1–8. 2 or more runs leaf collection and multiple batch inferences concurrently |
| TreeMemoryMB | 0 | Upper limit in MiB for the search tree (0–65536). 0 means automatic for shared search and 4096 MiB for serial search |
| C_init | 150 | Initial PUCT coefficient as a percentage. 150 means 1.5. 1–10000 |
| Softmax_Temperature | 100 | Softmax temperature for legal moves as a percentage. 100 means 1.0. 1–10000 |
| MaxMovesToDraw | 512 | Draw move count limit including the move count of the starting position. 0–100000 moves. 0 is treated as 100000 moves |
| MoveOverhead | 50 | Margin subtracted from the clock in ms |
| EnteringKingRule | CSARule27 | Existing core entering king declaration rule |
| FpuMode | Fixed | Value for unvisited moves. Fixed (0.5), Cumulative (accumulated on each selection), or Visited (sum over visited edges) |
| OutgoingVisitStats | false | Exclude the node's own evaluation from parent statistics, and include virtual visits in the FPU/Q average and PUCT visit count |
| FpuReductionMilli | 270 | 1000x the FPU reduction coefficient for internal nodes |
| RootFpuReductionMilli | 0 | 1000x the FPU reduction coefficient for the root |
| CpuctLogFactorMilli | 0 | 1000x the logarithmic term coefficient. 0 disables it |
| C_base | 28288 | Base visit count for the logarithmic term. 1–1000000. Has no effect while CpuctLogFactorMilli is 0 |
| CpuctLogAddOne | false | Add 1 to the visit count in the logarithmic term |
| RootHasOwnCpuct | false | Use dedicated initial coefficient and logarithmic term at the root |
| C_init_root | 150 | Root-specific initial PUCT coefficient as a percentage. 1–10000. Active when RootHasOwnCpuct is true |
| RootCpuctLogFactorMilli | 0 | 1000x the root-specific logarithmic coefficient |
| C_base_root | 28288 | Root-specific base visit count. 1–1000000. Active when RootHasOwnCpuct is true and RootCpuctLogFactorMilli is non-zero |
| RootCpuctLogAddOne | false | Add 1 to the visit count in the root-specific logarithmic term |
| CpuctStdevScaleMilli | 0 | 1000x the scaling factor for adjusting the exploration coefficient by standard deviation. 0 disables it |
| CpuctStdevPriorMilli | 200 | 1000x the prior standard deviation on the win rate scale |
| CpuctStdevPriorWeightMilli | 2000 | 1000x the weight of the prior variance |
| StagedExpansion | false | Adds children to the selection candidates one at a time, at a pace proportional to their priors. Cannot be combined with `FpuMode=Visited` or with root Dirichlet noise, forced visits, or prior boosting |
| RootExpansionTemperature | 100 | 100x the temperature that raises root priors to an exponent depending on the root win rate. 100 disables it |
| UCT_Threads | 1 | Number of workers searching the same tree. 1–8 |
| WorkerBatches | 2 | Number of batches held by each worker in a shared tree. 1–2. Does not affect serial search when `UCT_Threads=1` |
| Eval_Coef | 600 | Multiplier applied to the win rate’s log-odds to obtain the displayed score. 1–10000 |
| ScoreFromBestMove | false | When true, display the best move's win rate from the root side to move's perspective. Uses the root win rate when false or when the best move is unvisited |
| PV_Interval | 0 | Minimum output interval (ms) for principal variations during search. 0 outputs only on completion. Positive values check the interval upon completion of a simulation or inference batch |
| MultiPV | 1 | 1–600. When 2 or higher, display principal variations for top candidates during and at the end of search. Proven wins come first, proven losses last, with ties broken by visit count and then prior probability. nodes on each line is the completed visit count for that candidate; nps is the overall search speed. score on each line is converted from that candidate's win rate, and line 1 uses the best move's value regardless of ScoreFromBestMove. score is omitted if unvisited. When a win by declaration is possible at the root, only a single normal principal variation line is displayed |
| DebugMessage | false | When true, display visit count, prior probability, and win rate q from the root side to move's perspective for all root candidates at the end of search. Unvisited moves show q none. Turn-start intervals are displayed in `turn_start` |
| Resign_Threshold | 0 | Resignation threshold (in permille, 0–1000). Resigns if the best move's win rate falls below the threshold. 0 disables it. Does not resign based on win rate if unvisited |
| UCT_NodeLimit | 10000000 | Upper limit on completed root visit count including inherited visits (maximum 1000000000). Explicit 0 disables it |
| LoadModelOptions | false | When true, load the configuration file adjacent to the model at initialization and on isready |
| DrawValueMode | Fixed | Value of a draw. Fixed is always 0.5; Mover chooses the configured value by the side that played the previous move; Root chooses by the root's turn. In Mover mode, draws are not propagated to parents as proven outcomes |
| Draw_Value_Black / Draw_Value_White | 500 each | Sente/gote values for Mover mode (0–1000). Gives the configured value to the side that played the move and its complement to the opponent. A draw at the root itself is reported using the root's turn value |
| DrawValueBlack / DrawValueWhite | 500 each | Sente/gote values for Root mode (0–1000). Uses the configured value for the root's turn and its complement for the opponent's turn |
| HandRepetitionMode | Disabled | At non-root nodes, compares pieces in hand for identical boards within the last 16 moves, including game history prior to the root. LeafValue evaluates superior hands as a win and inferior hands as a loss at the leaf; Proven also propagates that outcome to parents as a proven result |
| TwofoldRepetition | false | Treats reappearance of the same position within the last 16 moves during search (including the root) as a draw, or as a loss for the checking side in perpetual check. Uses standard fourfold repetition for history prior to the root |
| HistoryWindowRepetition | false | Switches repetition detection for new non-root leaves to a method that checks for identical positions or superior/inferior pieces in hand 4–16 moves ago. Does not use standard fourfold repetition, TwofoldRepetition, or HandRepetitionMode |
| GenerateAllLegalMoves | true | When false, omits no-promotion moves for pawns, bishops, and rooks that can promote, and no-promotion moves for lances advancing to rank 2 of the enemy camp. All legal moves are accepted in `position` move sequences |
| Random_Ply | 0 | Last move count at which random move selection is enabled. 0 disables it. Prioritizes proven root outcomes and proven winning moves. Random selection excludes proven losing moves, sorts by visit count and then prior probability, and selects from moves up to just before the first unvisited move or the first move exceeding the cutoff, weighted proportionally to visit count raised to the inverse temperature. Uses OS-sourced randomness and cannot be reproduced via a seed |
| Random_Temperature | 10000 | Temperature used for visit count weighting (in permille) |
| Random_Temperature_Drop | 1000 | Temperature decrease every 2 moves (in permille; minimum temperature is 0.1) |
| Random_Cutoff | 15 | Allowed win rate difference from the top move (in permille) |
| Random_Cutoff_Drop | 0 | Cutoff decrease every 2 moves (in permille; minimum cutoff is 0) |
| PropagateOutcomeBounds | false | Propagates inverted child win/loss lower and upper bounds to the parent, proving positions whose lower and upper bounds match. Does not prove internal draws in Mover mode |
| CorrectProvenValues | false | Adjusts values of past visits to the proven value at nodes with proven outcomes and their ancestors |
| PreferMateDistance | false | Prioritizes proven winning moves by shortest distance and proven losing moves by longest distance |
| BestMoveMode | LowerConfidenceBound | Prioritizes proven wins, then draws/unproven, then proven losses. Visits picks the most-visited move when outcome and active mate distance conditions are tied. VisitGatedQ compares tied candidates exceeding the required visit count by Q when the root outcome is unproven and the reference move is a visited move in the middle tier. LowerConfidenceBound, in the same case, compares candidates whose visit count is at least a set fraction of the most-visited move by the lower confidence bound of their win rate. Neither can be combined with VisitLeadEarlyStop. Can be combined with time extension and visit-distribution early stopping, where those timing checks use the visit-count leader as the reference. During opening moves where random selection is active, random selection takes precedence |
| BestQExponent | 40 | Exponent for the required visit ratio used normally in `VisitGatedQ` |
| BestQFloorMilli | 180 | Lower bound (in permille) for the required visit ratio used normally in `VisitGatedQ` |
| BestQStrictExponent | 25 | Exponent for the required visit ratio used at low visit counts in `VisitGatedQ` |
| BestQStrictFloorMilli | 325 | Lower bound (in permille) for the required visit ratio used at low visit counts in `VisitGatedQ` |
| BestQStrictBelowVisits | 100 | Uses the low-visit-count criteria in `VisitGatedQ` when the root visit count is below this value |
| BestLcbSpread | Fixed | How `LowerConfidenceBound` obtains the standard error. Fixed uses a fixed standard deviation of 0.25 in win rate; Measured uses the standard error derived from the children's sum of squared values |
| BestLcbStdevsMilli | 1960 | Multiple of the standard error subtracted from the mean in `LowerConfidenceBound` (in permille) |
| BestLcbMinVisitsMilli | 150 | Visit count, relative to the most-visited move, that a candidate needs to be compared in `LowerConfidenceBound` (in permille). Candidates exactly at the ratio are included |
| BestLcbInPV | false | In `LowerConfidenceBound`, also follow the PV from the second move onward with the same rule |
| VirtualLoss | false | When true, temporarily includes pending visits awaiting batch evaluation as a win rate of 0 in the edge average when selecting moves during search |
| DiscardPendingLeafCollisions | false | Discards attempts that collide with a leaf awaiting inference and retains virtual visits until the batch finishes. Makes `DNN_Batch_Size` the upper limit on attempts |
| GpuProvider | CUDA | Execution provider when `Device` is 0 or greater. CUDA or DirectML (Windows only) |
| TensorRTCachePerConfiguration | false | When true, separates the cache into subdirectories per model content, GPU name, `DNN_Batch_Size`, input format, precision, and ONNX Runtime build. Requires `TensorRTCacheDir` and the CUDA 12 runtime |
| TensorRTTimingCache | false | When true, saves per-layer execution times measured by the TensorRT builder directly under `TensorRTCacheDir` and reuses them when building engines for other models or `DNN_Batch_Size` values. Requires `TensorRTCacheDir` |
| TensorRTContextMemorySharing | false | When true, shares working device memory across TensorRT execution contexts |
| TensorRTLayerNormFP32 | false | When true, runs Pow and Reduce inside LayerNorm in FP32 in TensorRT FP16 engines. Engines are rebuilt in a subdirectory whose name includes `layer-norm-fp32` |
| TensorRTBatchProfiles | `<empty>` | Additional batch upper bounds for basic-format TensorRT models. Example: `16,32,48,64`. Specify unique ascending integers at least 1 and less than `DNN_Batch_Size`; `DNN_Batch_Size` is automatically appended at the end. Empty uses a single profile. Combining with token format or `TensorRTGraph` is an error |
| InferenceThreads | 1 | Number of threads ONNX Runtime uses within a single operator. 1–256. Runs CPU inference (`Device=-1`) across multiple cores |
| NNCacheStorage | FullPolicy | Policy stored per cache entry. FullPolicy stores all 2187 values; LegalMoves stores only the policy entries for legal moves |
| NNCacheWays | 1 | Number of cache slots a position can occupy (1–16). 1 maps each position to a single hash slot and overwrites on collision. 2 or more lets a position use any slot in a contiguous set. When the set is full, FullPolicy replaces the least recently used slot and LegalMoves replaces the slot whose entry was written earliest (entries themselves are still overwritten oldest first in write order). With FullPolicy, the per-slot usage time slightly reduces the number of entries for the same NNCacheMiB |
| NNMinBatchSize | 1 | Minimum execution width (1 to DNN_Batch_Size). Missing rows duplicate the same position, and only outputs for real positions are used |
| TensorRTPadToGraph | false | When TensorRTGraph is enabled, pads partial batches up to DNN_Batch_Size rows and runs them with CUDA Graph. Outputs of added rows are discarded |
| MoveHorizonTime | false | Computes minimum, optimum, and maximum time from move count and MaxMovesToDraw. false uses a fixed formula of 1/30 of remaining time plus increment and byoyomi |
| NetworkDelay | 400 | Communication margin (ms) for the move-count-based time allocation formula |
| NetworkDelay2 | 1400 | Margin (ms) subtracted from main time against sudden death in the same formula |
| MinimumThinkingTime | 2000 | Minimum thinking time (ms) in the same formula. Remaining clock takes precedence |
| SlowMover | 100 | Multiplier (%) for optimum time in the same formula |
| RoundUpToFullSecond | true | Rounds thinking time up to full-second boundaries in the same formula |
| VisitLeadEarlyStop | false | After 1/10 of the normal budget and the minimum time have elapsed, stops if the visit-count gap between the leader and the move it is compared against (normally the runner-up) exceeds the estimated remaining visits. Stops at the minimum time if there is only one legal move. Requires BestMoveMode=Visits |
| ExtendCloseSearch | false | From move 21 onward, if remaining main time exceeds twice the normal budget at check time and the top two moves have close visit counts or the runner-up has a higher win rate, extends once by up to 2x |
| VisitDistributionInterval | 100 | Number of completed root visits accumulated between distribution comparisons |
| MinVisitKLGainMicros | 0 | Stops after minimum time if the KL increment of the visit distribution since the previous check falls below this value in millionths per visit. 0 disables it |
| PolicyKLTime | false | Multiplies the normal budget (before history adjustment) by 4x the KL divergence from visit distribution to policy (clamped to 0.5x–4x). Even with UseTimeHistory, increases from KL adjustment are capped at 4x the original budget. Respects minimum/maximum time and the hard deadline, and does not re-adjust after a close-search extension triggers |
| CompareConvergingLines | false | In VisitLeadEarlyStop checks, after 1/8 of normal budget, compares against the third-place move if the principal variations of the leader and runner-up converge 2 or 4 plies ahead |
| LcbLeadEarlyStop | false | After 1/10 of normal budget and minimum time have elapsed, stops if no other move could exceed the lower confidence bound of the move chosen by `LowerConfidenceBound`, even if each received all estimated remaining visits and its standard error shrank accordingly. This is an approximation: current means are held fixed, and a drop in the chosen move's mean is not anticipated. Moves that cannot reach the BestLcbMinVisitsMilli ratio are ignored; the search continues if an unvisited move could reach it, or if the most-visited move receiving all remaining visits could push the chosen move below that ratio. Stops at minimum time if there is only one legal move. Works only while main time remains, and requires BestMoveMode=LowerConfidenceBound. CompareConvergingLines does not apply to this check, and ExtendCloseSearch decides its extension once the normal budget is reached |
| FutileVisitsThresholdMilli | 0 | At the root, does not select a move whose visit count plus the remaining-visit bound cannot reach this fraction (in permille) of the most-visited move's visits. 0 disables it. The remaining-visit bound is the smaller of the remaining visit limit and, for searches with a time limit (including `go movetime`) after 1/10 of normal budget, an estimate from the visit rate so far and the remaining budget including any possible ExtendCloseSearch extension. Later budget increases by PolicyKLTime are not included in the estimate. If only excluded moves are selectable, one of them is chosen |
| UseTimeHistory | false | Divides the next normal budget by the average of actual time / normal budget in the same game. Adjustment is clamped to 0.5x–2x and stays within minimum/maximum time. Reset on game start/end and on move rewind or branching. If the GUI sends only `position sfen <current position>` every move, history is reset every move and adjustment does not take effect |
| CountBatchDuplicateMisses | false | When caching is enabled and batch width is 2 or more, sums per search the number of rows whose input matches an earlier miss in the same batch and reports it via `info string nn_batch_duplicate_misses`. Duplicate rows are still passed to inference |
| ImmediateCacheHits | false | During batch collection, immediately expands leaves that hit the NN cache and reflects their visits in subsequent selections. Does not backfill inference rows for cache hits |
| ImmediateKnownLeaves | false | During batch collection, immediately reflects terminal, proven, or depth-limit leaves and continues collection. Immediate reflections are capped at the width of 1 batch |
| BatchTreePercent | 0 | At the start of each batch collection, collects up to the specified percentage (1–100%, rounded down, minimum 1 row) of the tree's node count. 0 disables it. Always capped by `DNN_Batch_Size` and evaluator capacity |
| PrefetchRows | 0 | Reserves the specified number of rows in each batch for prefetching (requires `UCT_Threads` of 2 or more, `NNCacheMiB` of 1 or more, and a value below `DNN_Batch_Size`; cannot be combined with `StagedExpansion`). Leaves are collected up to the remaining width, and the remaining rows, including rows left empty when fewer leaves are collected, are filled with unevaluated positions found by descending in order of selection score. To compare with the same number of leaves as without prefetching, raise `DNN_Batch_Size` by the same amount. Prefetched results are only stored in the NN cache and do not change visits or tree statistics. When enabled, the number of prefetch rows per search is reported as `info string nn_prefetch_rows`. 0 disables it |
| ReuseSubtree | false | Carries over visit statistics and principal variations of the actually played branch if the starting SFEN (including move count) matches and the move sequence continues |
| ReuseSubtreeMaxNodes | 0 | Maximum node count of a subtree to re-root. 0 removes the count limit |
| MovePathSubtreeReuse | false | When `ReuseSubtree=true`, allows reusing subtrees with `DrawValueMode=Mover` or proven by normal repetition as well. In serial search, also allows subtrees exceeding half capacity |
| GraphSearch | false | Merges children that reach the same position through different move orders into one node, and recomputes a node's win rate from its own evaluation and its children's win rates weighted by edge visits. Only children reached by a capture, drop, promotion or pawn/lance/knight move whose board differs from every position on the path are shared per ply; other children stay separated by the preceding moves. Requires `UCT_Threads=1`; incompatible with `CorrectProvenValues`, `PV_Mate_Search_Threads` and `RootChildMateSearchThreads`. The tree is not carried over and each move starts from a new tree. Keys and the table (up to about 110 bytes per node, about 150 bytes with `TranspositionStats`) count toward `TreeMemoryMB`, so the node limit is lower |
| TranspositionStats | false | Without changing the search, reports per search via `info string transpositions` how many new children had a position already in the tree, how many could be shared under the `GraphSearch` rules, how many visits passed through them, how many leaves were closed by repetition, perpetual check, in-search repetition or hand superiority (`path_results`), how many of those had an ancestor that can be shared (`below_shared`), and how many matched a position above that ancestor (`crossing_shared`, results that may be used by another move order). Requires `UCT_Threads=1`. Without `GraphSearch`, the keys and table used for counting (up to about 150 bytes per node) are allocated outside `TreeMemoryMB` when the searcher is created |
| USI_Ponder | false | Accepts `go ponder` and `ponderhit`, and appends the principal variation's reply to `bestmove` |
| Stochastic_Ponder | false | Searches the opponent's turn with the predicted move undone during pondering |
| LeafMatePlies | 0 | Maximum plies for short checkmate checks run before inference on unexpanded non-root positions (0, 1, 3, or 5). 0 disables it. Leaves confirmed to have checkmate are marked as proven wins. |
| LeafDfpnNodesLimit | 0 | df-pn node limit run before inference on unexpanded non-root positions (0–10000). 0 disables it. When short checkmate checks are also enabled, checks leaves where no checkmate was found there. |
| RootMateSearch | true | Runs root df-pn on a dedicated CPU thread in parallel with MCTS. Adopts the first move of any checkmate verified against game history and move count limits. Even with MultiPV, outputs only the single proven line with `score mate`, and does not apply the resignation threshold. |
| RootDfpnNodesLimit | 0 | Node limit for root df-pn. 0 means no node limit. |
| RootDfpnTimeMillis | 300 | In timed search, if MCTS finishes first, waits for df-pn to finish until this time (ms) from `go`. Also respects the turn time limit and hard deadline. Does not wait additionally for 0, explicit `go nodes`, or `stop`. Alias: `DfPn_Min_Search_Millisecs`. |
| DfPn_Hash | 2048 | Transposition table size (1–4096 MiB) used for root df-pn. Allocated together with the dedicated thread when enabled, and reused across turns. |
| PV_Mate_Search_Threads | 0 | Number of threads (0–8) that follow the most-visited moves from the root and run df-pn on positions not yet checked (excluding the root). 0 disables it. Checkmates verified against game history and move count limits are written to the tree as wins of the node. Checked marks are kept only during the search of the turn. Cannot be combined with `CorrectProvenValues`. The helper threads share the CPU with the search threads and the root df-pn. |
| PV_Mate_Search_Nodes | 500000 | df-pn node limit per position on the principal variation (1–10000000). The transposition table is sized in proportion to the node limit, 1–1024 MiB. |
| RootChildMateSearchThreads | 0 | Number of threads (0–8) that run df-pn on the root's children in descending visit order. 0 disables it. Checkmates and the combination restriction are the same as `PV_Mate_Search_Threads`. Keeps its own checked marks, so a position is searched with each option's node limit. |
| RootChildMateSearchNodes | 20000 | df-pn node limit per root child (1–10000000). |

Root and leaf df-pn trace all legal replies by the defender and confirm that every branch ends in checkmate under the game history and terminal rules before adopting the result. If a branch cannot be reconstructed or the verification budget is exhausted, MCTS search is used instead. When a checkmate is adopted at the root, the longest verified branch is displayed. `LeafMatePlies` also checks the game rules on all branches that prove checkmate. For details on judgment and measurement methods, see the [rshogi-mcts README](../rshogi-mcts/README.en.md).

Root df-pn also searches the position given by `position` during `go ponder`, and continues the same search after `ponderhit`. During stochastic pondering, MCTS continues even if a proof is found, and the proof is used on a matching `ponderhit`. If the prediction misses, the proof is discarded. A proof is used only for that turn, and any already submitted inferences are collected before returning a move. Previously, `RootDfpnTimeMillis=0` disabled the option's time limit; in timed search, a limit of half the shorter of the normal budget and the hard deadline minus elapsed time was applied. Now it sets the additional wait time after MCTS finishes to 0, while df-pn runs in parallel during MCTS.

With `ReuseSubtree=true`, the GUI sends the starting position and all subsequent moves via `position`. `go nodes N` is the upper limit on newly added completed visits for the current search. `UCT_NodeLimit` applies to the completed root visit count including inherited visits, and also takes effect for ponder and infinite searches. If inherited visits alone already reach the limit, the engine responds using that root's information. `info nodes` and NPS are computed from completed visits in the current search, while candidate move comparisons include inherited visits. With `DebugMessage=true`, inherited visit counts and per-searcher cumulative discard counts by reason are displayed.

Reuse requires matching the starting SFEN (including move count), the previous move sequence, and the game/configuration generation. Additional moves are followed to select the subtree, and a new root is used on move branching, rewinding, or an unexpanded branch. With `DrawValueMode=Root`, or when `TwofoldRepetition=true` or `HandRepetitionMode` is enabled under normal repetition detection, a new root is used for positions with extended history. In the default reuse mode, a new root is also used when `DrawValueMode=Mover` or when the subtree contains outcomes proven by standard fourfold repetition or perpetual check.

With `MovePathSubtreeReuse=true`, subtrees can also be reused when `DrawValueMode=Mover` or when the subtree contains outcomes proven by normal repetition. In either mode, when re-rooting a branch, any subtree exceeding a positive `ReuseSubtreeMaxNodes` limit is discarded. When continuing search from the same root on a normal ponder `ponderhit`, this limit does not apply. The default of 0 imposes no additional node count limit. Node count tracking in shared search is performed when `ReuseSubtreeMaxNodes` or `BatchTreePercent` is enabled.

Shared search makes the advanced branch the new root at the start of the next search, carrying over visit statistics and proofs. The rest of the tree is handed off to a reclamation thread. Even on deadline expiration or `stop`, the root is finalized and only additional search is skipped. Normal ponder `ponderhit` continues from the same root, while stochastic pondering re-roots to the node corresponding to the reply. Already submitted inferences are collected before the search joins.

With `UCT_Threads=1`, in the default reuse mode, if the subtree's node count or edge count exceeds half of its respective capacity, search starts with a new tree. With `MovePathSubtreeReuse=true`, subtrees up to full capacity are eligible for reuse. Compaction is performed during preparation for the next search; if aborted by half the normal budget, minimum thinking time, `stop`, or a `ponderhit` deadline, a new tree is searched with the remaining time. If search stops due to insufficient capacity, the completed results are returned and that tree is discarded.

With `HistoryWindowRepetition=true`, positions 4, 6, ..., 16 moves back (including game history) are checked from nearest to farthest, and the outcome is finalized as soon as an identical position or an identical board with superior/inferior pieces in hand is found. The first reappearance of an identical position is a draw, perpetual check is a loss for the checking side, and an identical board with superior pieces in hand is a win while inferior pieces in hand is a loss. On new non-root leaves, the move count limit is checked first. If nothing matches within the window, evaluation proceeds to position checks such as win by declaration or no legal moves. Repetition detection is handled entirely by the history window and does not fall through to standard fourfold repetition, `TwofoldRepetition`, or `HandRepetitionMode`. Short checkmate checks and root/leaf df-pn proof verification also use the same terminal judgment as MCTS. This repetition setting and its proven outcomes do not prevent subtree reuse. If a leaf closed by repetition is actually played, that position is expanded as the root.

Root cpuct and FPU coefficients are applied on every selection at the new root. The sums of values, squared deviations, and selected prior probabilities accumulated in nodes do not include these coefficients and are carried over. Visit distribution KL uses the new root's per-move visit counts as the initial baseline. The time budget is recalculated for each search, and in-game time usage history follows the rules of `UseTimeHistory`.

`Draw_Ply` is an alias for `MaxMovesToDraw`. `setoption` accepts either name with the same range and units, and uses the last validly accepted value. `usi` advertises the canonical name.

For a model named `model.onnx`, the companion file name is `model.onnx.ini`. Write one entry per line in UTF-8 (BOM allowed), such as `Softmax_Temperature=174`. Blank lines and lines starting with `#` are skipped. Settings explicitly specified via `setoption` (including aliases) take precedence. Applied values can be checked via `info string name=value`. Unknown names, invalid values (including on lines overridden by explicit settings), or specifying the model path or load switch in the companion file result in an error, and none of the settings from that file are applied. If the file does not exist or loading is disabled, explicit settings and engine default values are used.

With `BestMoveMode=VisitGatedQ`, proven wins have the highest priority, proven draws and unproven moves share the middle tier, and proven losses come last. When the root outcome is unproven and a visited move in the middle tier becomes the reference move, candidates in the same tier are compared. The reference move is the most-visited move in the middle tier, with ties broken by higher Q. Q is the average visit value from the root side to move's perspective (1 for a win, 0 for a loss), using the configured draw value for proven draws.

Letting d be twice the Q difference from the reference move clamped to 0–1, the required visit ratio is `max((1 − d)^exponent, floor)`. The engine switches to a higher-Q move only if the candidate's visit count strictly exceeds the product of the maximum visit count and this ratio. By default, when the root has fewer than 100 visits, an exponent of 25 and floor of 0.325 are used; at 100 visits or more, an exponent of 40 and floor of 0.18 are used.

With `BestMoveMode=LowerConfidenceBound`, the tiers and the reference move are the same as in VisitGatedQ, except that when several moves share the maximum visit count, the reference move is the one with the higher prior rather than the higher Q. Among candidates in the same tier whose visit count is at least BestLcbMinVisitsMilli / 1000 times the reference move's visit count, the engine compares the lower confidence bound, Q minus k × standard error, and picks the largest (k is BestLcbStdevsMilli / 1000). When bounds are equal, the move ranked higher by visit count and then prior is kept. The standard error is `0.25 / √(visits + 1)` with Fixed, and with Measured it is the square root of the variance from the child's sum of squared values divided by the visit count. So that the variance does not collapse to 0 at low visit counts, Measured mixes in the largest possible win-rate variance, 0.25, with weight `1 / visits²`, and uses a standard deviation of 0.5 for a move whose child has no statistics. Proven draws have a width of 0. The sum of squared values is kept in a separate area only with Measured, so the tree's capacity does not change.

A candidate's win rate from the root's turn perspective is 1.0 for a proven win, 0.0 for a proven loss, and the average over completed visits otherwise. When converting to `score cp`, the win rate is clamped to 0.001–0.999.

Early stopping and time extension are active in timed searches with main time remaining. They do not apply to node-limited, fixed-time, infinite, or byoyomi-only searches. When a clock is also specified alongside a node limit, the fixed formula is used. The minimum time for the fixed formula is 0, so when main time and byoyomi are both used, search may stop before entering byoyomi.

The hard deadline is measured from search start and subtracts only `MoveOverhead` from remaining main time + byoyomi. `NetworkDelay` is subtracted within the move-count-based allocation formula. Even after extension, the formula's maximum time and the hard deadline remain the upper bounds.

`Cumulative` subtracts "coefficient × square root of accumulated prior probability" from the parent's average win rate, with a lower bound of 0. The denominator for the parent's average win rate is normally the completed visit count, or the sum of completed visits and virtual visits when `OutgoingVisitStats=true`.

Accumulated prior probability also counts re-selections of the same move. During batch collection, when stepping back one ply from a child blocked by reservations and re-selecting at the parent, the selected move's prior probability is also added. Accumulated values are retained even after reservations are cancelled. Nothing is added when immediately selecting a proven win or when there are no candidates.

`Visited` counts the prior probability of each edge with completed visits once per edge and uses the reduced value directly. `FpuReductionMilli` and `RootFpuReductionMilli` are specified in permille on the win rate scale.

The exploration coefficient is `initial + factor × ln(1 + (N + offset) / base)`. N is the parent's visit count including reservations, and offset is 1 when AddOne is enabled. When `RootHasOwnCpuct` is disabled, the root uses the same settings as internal nodes.

Standard deviation adjustment multiplies the exploration term by `1 + scale × (stdev / prior − 1)`. With 1 or fewer completed visits, the multiplier is 1. The standard deviation is computed using win rate 0.5 as the origin with a weight of 1 per visit. In serial search, in addition to the `TreeMemoryMB` arena, cumulative FPU allocates 4 bytes and standard deviation adjustment allocates 8 bytes per maximum node count when enabled.

Supports `go nodes`, `go movetime`, `go btime/wtime` with `binc/winc`, `byoyomi`, `go infinite`, and `stop`. Thinking time is measured from when `go` is received, including reclamation of the previous search, model initialization, and root preparation. nodes is the number of completed MCTS simulations. In positions with a checkmate when `RootMateSearch=true`, the visit count and move for `go nodes N` may vary depending on whether df-pn or MCTS finishes first. depth is the length of the principal variation. In serial search, hashfull displays the larger of the node and edge arena utilization rates in permille. Evaluation request count is output in `info string evaluations`, actual backend call count in `nn_calls`, hit count in `cache_hits`, and allocated cache size in `cache_bytes`.

When `DNN_Batch_Size > 1`, a single worker reserves multiple unevaluated leaves and runs batch inference (synchronous inference when `InferenceSlots=1`; 2 or more is described below).
`ImmediateCacheHits`, `ImmediateKnownLeaves`, and `BatchTreePercent` take effect only when `DNN_Batch_Size` is 2 or greater.
`ImmediateCacheHits` additionally requires `NNCacheMiB > 0`. Cache hits count toward that batch's collection width,
while known leaves can be reflected immediately separately up to the same width. When both are enabled, up to twice the collection width of leaves can be reflected immediately in a single collection.
The initial root evaluation is 1 position, and smaller batches also occur depending on visit count, time, stop, and the number of simultaneously selectable leaves.
`DNN_Batch_Size` is an upper limit, not a directive to infer that exact number of positions every time. Visit reservations are distinguished from
completed visit counts, and both `go nodes` and reported nodes use completed simulation counts.
Because batch search changes leaf selection order via pre-evaluation visit reservations, it does not guarantee matching bestmove, PV, or value with
scalar search at the same node count, nor does it guarantee speed or playing strength improvements. The default of 1 preserves the scalar path.

With `OutgoingVisitStats=true`, a node's visit count and win rate sum accumulate only the results of moves played from that node. A leaf's initial evaluation is returned to the incoming edge. The root's initial evaluation is also not counted toward `go nodes`, and `info nodes` reports new completed visits through the root's edges. When combined with `FpuMode=Cumulative`, FPU divides the sum of move outcomes by the sum of completed visits and virtual visits, and reduces it according to the accumulated prior probability. With this combination, when the sum of outcomes is 0, FPU is 0.

With `StagedExpansion=true`, each visit to a parent gives one seat to the move, among moves sorted by descending prior, whose weight divided by (seats already received + 1) is largest. When the seat goes to a move that is not yet a selection candidate, the visit descends into that move; otherwise PUCT compares only the candidate moves. Unvisited moves do not compete with candidates through FPU. The count of selections from the parent includes virtual visits awaiting inference. If no candidate can be entered because they are proven wins or similar, the next move is added before its seat comes. If the candidates are only waiting for inference, the next move is not added, and the attempt is handled like any other leaf awaiting inference.

Setting a temperature T with `RootExpansionTemperature` changes the root priors to `prior^(w + (1 - w) / T)`, where w is the root win rate. The lower the win rate, the stronger the effect of T; T > 1 flattens the priors. With `StagedExpansion=true`, it applies only to the seat-allocation weights and leaves the PUCT priors unchanged. With `StagedExpansion=false`, the renormalized values are used as the root PUCT priors.

With `DiscardPendingLeafCollisions=true`, leaves awaiting inference remain selectable, and colliding attempts are discarded along with their paths. Virtual visits along those paths remain included in the Q denominator and exploration term until batch inference finishes. Cache hits and known leaves are reflected immediately, and each consumes 1 attempt just like a collision. With `DNN_Batch_Size=128`, up to 128 attempts are made. Valid reservations are also counted so as not to exceed the specified completed visit count. With `UCT_Threads=1`, even when `InferenceSlots` is 2 or more, a single thread manages the tree and inferences are applied in submission order.

If the root outcome becomes proven during batch collection, unsubmitted inference rows are cancelled. Also, with `DrawValueMode=Fixed`, internal draws are proven as well, so search may finish before reaching the `go nodes` limit.

Only when batching is enabled, a separate `info string` line outputs `nn_positions` (number of positions passed to the backend),
`nn_batch_limit` (configured limit), `nn_batch_mean` (nn_positions / nn_calls; 0 if called 0 times),
`mcts_batch_workspace_bytes` (reservation, input, and output buffers), and `cache_batch_workspace_bytes`
(batch buffers for the cache wrapper). Cache hit count is measured in positions.
The format of the existing `info string nn_calls ... cache_hits ... cache_bytes ...` line does not change.

With `DNN_Batch_Size > 1`, `info string nn_batch_rows 1:2 3:5` reports rows:calls across all slots in ascending row order. Cache hits, terminal leaves and collisions add no rows. With no calls, only the field name appears. With `DiscardPendingLeafCollisions=true`, `DNN_Batch_Size=48`, and `MaxBatchRows=32`, collection ends after 48 attempts or 32 input rows, whichever comes first. Prefetch space comes out of those 32 rows. Execution width and padding settings stay unchanged.

`NNCacheStorage=LegalMoves` keeps full-input matching intact while shrinking each entry to legal-move labels, pre-temperature logits, and value.
This increases the number of entries that fit within the same `NNCacheMiB`. Although the values read by the search are identical to FullPolicy,
the replacement strategy (a write-ordered ring buffer) differs, so hit counts will not match FullPolicy.

`GpuProvider=DirectML` is used by pointing `ORT_DYLIB_PATH` to a Windows build of ONNX Runtime that includes DirectML (`onnxruntime.dll` and `DirectML.dll`).
It also runs on non-NVIDIA GPUs. TensorRT, `CudaTF32`, and CUDA-specific build features have no effect.
Operators unsupported by DirectML are executed on the CPU by ONNX Runtime.

The subdirectory name for `TensorRTCachePerConfiguration=true` is generated from a hash of the `.onnx` file contents, the GPU product name reported by the CUDA Runtime,
`DNN_Batch_Size`, input format, precision settings, and a hash of ONNX Runtime build information.
Changing the model, GPU, `DNN_Batch_Size`, or ONNX Runtime will not load a stale engine. TensorRT, CUDA, and driver versions, as well as external weight files stored outside `.onnx`,
are not included in the name, so change `TensorRTCacheDir` when those change.

With `TensorRTGraph=true`, the CUDA Graph session uses a dedicated engine with exactly `DNN_Batch_Size` rows. It uses a separate cache directory from the variable-batch engine, so the session rebuilds its engine on first use even if you have a previous cache.

When `TensorRTBatchProfiles` is specified, the smallest upper bound that fits the input row count is selected, and inference runs for the actual row count using a session optimized for that bound.
Because a separate TensorRT session is created per inference slot for each range (including the final range up to the maximum batch size),
model loading time and GPU memory usage scale with the number of ranges × `InferenceSlots`.
Regardless of `TensorRTCachePerConfiguration`, caches are separated per combination of all bounds and per range.

When using a u8 model converted with `compact_basic_onnx.py` on TensorRT, the entire graph is expected to run on the TensorRT EP.
The leading Cast/Expand operations are supported by TensorRT. If the graph is partitioned and a dynamically shaped intermediate tensor becomes an input to the TensorRT EP,
session construction may fail.

`TensorRTTimingCache` is intended to shorten build time for the second and subsequent engines. Engines built with a timing cache
may select different layer implementations than engines built without one, so the lowest digits of the output may not match.
Engine storage locations are separated per combination of timing cache, context memory sharing, and LayerNorm FP32 settings.
Only place timing cache files created on trusted machines.

`go ponder` accepted when `USI_Ponder=true` pauses the clock and starts the normal budget upon `ponderhit`. `stop` immediately stops search and returns a move. With `USI_Ponder=true`, the second move of the principal variation is output after `ponder` in `bestmove`. With `Stochastic_Ponder=true`, the engine searches the opponent's turn with the last move in `position` undone, and advances that move on a hit. If the move list is empty, it falls back to normal pondering. Both default to false. `isready` during pondering returns `readyok` while keeping the search running. Intermediate principal variations are not displayed while searching the opponent's turn. On a hit, the predicted move's branch is carried over into that search even when `ReuseSubtree=false`. To also use the opponent's tree after a miss, set `ReuseSubtree=true`.

Opening books, `go depth`, `go mate`, and `go searchmoves` are not supported. Unsupported go parameters produce an error rather than being silently ignored. `go infinite` waits until stop before sending bestmove even if the tree is full or the game is terminal. A normal go may end early due to the memory limit.

Use it as a standard external USI engine from GUIs, existing tournament tools, and CSA clients. Specify `DNN_Model` and other settings as individual USI options. NNUE EvalFile and edition settings are not needed. To preserve the move sequence of the position, pass `position startpos moves ...` or a starting SFEN with moves.

`isready` finishes loading the model and running one warmup before returning readyok. Internal draw evaluations are not sent as USI game-end notifications. Because a fallback move is returned at a root that has legal moves, keep total move count limits and fourfold repetition adjudication aligned with the runner.

When `DNN_Batch_Size > 1`, in addition to scalar warmup, the engine runs one inference at the specified maximum batch size without cache deduplication
before returning readyok. A model where all inputs and outputs support dynamic batch sizes is required.
Fixed-batch models, maximum-batch inference failures, and allocation failures result in explicit errors.
The engine does not retry by falling back to CPU, changing precision, or shrinking the batch size.
Option changes stop and join any running search, discard the model, cache, and searcher, and rebuild them on the next isready or go.
An isready during search does not recreate the running session.

With `UCT_Threads=2..8`, workers select and expand the same tree. With `WorkerBatches=2`, each worker collects leaves into one batch while the other batch is being inferred. With `WorkerBatches=1`, each worker sends its batch directly to a free inference slot, applies the results to the tree upon completion notification, and then collects the next leaves. Batch workspaces and leaf mate searchers are reused across subsequent searches.
The upper bound on leaves awaiting inference is `UCT_Threads × WorkerBatches × DNN_Batch_Size`. More pending leaves mean more unapplied evaluations, which can reduce search quality at the same visit count.
Requires `DNN_Batch_Size > 1` and `InferenceSlots=2..8`, and cannot be combined with `CorrectProvenValues=true`.
Even at the same visit count, the chosen move and evaluation score may vary due to execution order across threads.
Each node's edges are stored in a contiguous array. Each child node is exclusively owned by the child slot at the same index as its corresponding edge. On `isready`, `usinewgame`, `gameover`, or option changes after search completes, the old root is handed off to the reclamation thread. `isready` during normal search advances the reuse generation, while `isready` during pondering preserves both the search and the generation and returns `readyok`.

`TreeMemoryMB` in shared search is the safety limit for nodes, edge arrays, and child ownership slots combined across both live trees and trees awaiting reclamation. The default `0` uses half of the smaller of installed memory and any obtainable runtime environment limit, or 4096 MiB if neither can be obtained. If the next allocation would exceed the limit, expansion stops and completed results for that move are returned. Stopping due to the limit can be checked via `shared_memory_limit` in `info string evaluations`. To keep using the previous default, explicitly set 4096. With `DebugMessage=true`, `info string tree` outputs visit count, tree byte size, and pending reclamation information.

`InferenceSlots` is the maximum number of concurrent inferences shared across all workers. The number that can run concurrently is the smaller of `UCT_Threads × WorkerBatches` and `InferenceSlots`.
Each slot uses a dedicated inference session. Setting `InferenceSlots >= UCT_Threads` with `WorkerBatches=1` allows all workers to request inference simultaneously. Combinations such as `UCT_Threads=4` and `InferenceSlots=2` are also valid; workers wait for a free slot while all slots are busy.
`InferenceThreads` is the number of CPU threads used inside an inference session.

`InferenceSlots=1` performs synchronous inference on the search thread as before. With 2 or more, a separate inference session using the same model, settings, and device
is created for each slot. Because `isready` creates and warms up each session serially,
all sessions can share the same `TensorRTCacheDir`. Memory for sessions and input/output buffers increases with the number of slots.
Combining with `DNN_Batch_Size=1` causes an error on `isready` or `go`. When `TensorRTGraph=true`, a CUDA Graph session is created per slot and captured during `isready` warmup (a few full batches). This assumes that ONNX Runtime's TensorRT EP captures after one normal execution (verified with ONNX Runtime 1.24).

With `UCT_Threads=1`, the search thread performs tree updates and NN cache lookups/insertions, applying inference results in submission order. Therefore,
given the same initial state, slot count, and fixed visit count, search results do not vary with worker completion order.
When ending search due to stop, deadline, or similar, all submitted inferences are collected before responding. As a result, the time from `stop` to
`bestmove` includes the remaining execution time of already submitted inferences.
`info string nn_calls` and `nn_positions` are totals across all slots.

`NNCacheMiB` matches the full input of the selected format and stores outputs before legal-move filtering and temperature scaling. Regardless of `ReuseSubtree`, the cache is retained throughout the same game. It is discarded on `usinewgame`, `gameover`, and option changes. Because the specified capacity is allocated and initialized on `isready`, that much resident memory is required. The limit applies to keys, outputs, metadata, and feature buffers, excluding allocator overhead and memory for the model, ORT, and search tree. It is designed to preserve results at fixed visit counts; under time limits, the completed visit count may change.

For `UCT_Threads=1`, `TreeMemoryMB` is the budget for the node/edge arena. 0 resolves to 4096 MiB. One edge is 40 bytes, so for a middlegame position
1 GiB holds roughly 250,000–300,000 nodes. In addition, depending on enabled features, auxiliary arrays for cumulative FPU, standard deviation,
outcome proofs, and leaf mate records require up to about 24 B per maximum node count.
With the default Windows allocator, commit charge is incurred as soon as this capacity is reserved.
When running many engines simultaneously in a match tool or similar, specify `TreeMemoryMB` explicitly for each engine.

The MCTS batch workspace and cache batch workspace are accounted separately on top of the `TreeMemoryMB` and
`NNCacheMiB` budgets. `mcts_batch_workspace_bytes` includes leaves, paths, and
input/output buffers for all slots. In serial search, it also includes visit reservation storage sized to the arena limit.
In shared-tree search, visit reservations are stored inside nodes and edges, and the displayed batch workspace is the total of each worker's batch and search workspace.
With `UCT_Threads=1`, for both synchronous batching and multiple slots, reservation metadata is initialized incrementally only for nodes and edges added to the tree.
With multiple slots, no dedicated cache batch workspace is allocated; each slot's buffers are reused instead.
The MCTS batch workspace is still required even when `NNCacheMiB=0`. With the default `DNN_Batch_Size=1`, both are 0 B.

`stm-tokens-v1` models take int64 `tokens:[B,96]` and return the same policy2187 / value1 outputs. The 81 squares and 14 hand-piece count slots (seven for each side) are normalized to the side to move's perspective, followed by a final token indicating the original sente/gote side. History is not included in the input; adjudication such as fourfold repetition and perpetual check is handled by the search. The following 3 metadata entries are required. Unknown formats, inconsistent metadata, or shape/dtype mismatches result in a load error.

| metadata | Value |
|---|---|
| rshogi.input_format | stm-tokens-v1 |
| rshogi.policy_format | direction-destination-2187-v1 |
| rshogi.value_format | stm-expected-score-sigmoid-v1 |

`stm-tokens-v2-attacks`, `stm-tokens-v2-position`, and `stm-tokens-v2-attacks-position` models take u8 `tokens:[B,W]`. The first 96 columns are the same tokens as in `stm-tokens-v1`, followed by 6 columns of whole-position features (for formats that include `position`) and 81×33 columns of per-square attack and threat features (for formats that include `attacks`). The threat features indicate whether the piece on the square is attacked by the opponent, whether it is attacked by the opponent and undefended by its own side, and whether it attacks two or more opposing pieces other than pawns. Set `rshogi.input_format` in the metadata to the format name, and use the same values as in `stm-tokens-v1` for the other two entries. Among the whole-position features, the points required for an entering king declaration are generated from `EnteringKingRule`, and the number of moves until a draw is generated from `MaxMovesToDraw`, so set both to the same values as in training. The number of moves until a draw is included in the inference cache lookup.

value is the expected score for the side to move (1 for a win, 0.5 for a draw, 0 for a loss). Match settings such as `EnteringKingRule` to the rules used when training the model. For token-format model definitions and export, see the [Python package](../../python/rshogi-dl/README.md). Basic-only APIs in existing tools do not accept token models.

`TensorRT=true` requires a GPU-enabled ONNX Runtime and the NVIDIA TensorRT libraries compatible with its TensorRT execution provider. Both token-input models and basic-format input (`input1`, `input2`) models are supported. The model's input format is detected from metadata before loading. Set `Device` to the CUDA device id. Operators not handled by TensorRT are executed via ONNX Runtime's CUDA provider or similar. Inference values may differ between TensorRT FP16 and standard CUDA.

On the first `isready`, a TensorRT engine is built for inputs of size 1 to `DNN_Batch_Size`. When running multiple processes, pre-build the cache with a single process using the same model, settings, and GPU. Specify a new cache directory whenever you change the model contents (including replacing a model under the same name), profile settings, ONNX Runtime or TensorRT version, or GPU.

`TensorRTGraph=true` works with both basic format (float / u8) and token format. It requires `TensorRT=true`, `DNN_Batch_Size > 1`, and the CUDA 12 runtime (`libcudart.so.12` on Linux, `cudart64_12.dll` on Windows). The entire model must be assignable to TensorRT. It allocates a dedicated session and GPU buffers for full batches, while batches whose padded execution width (including `NNMinBatchSize`) does not reach full size run on the regular TensorRT session. With `TensorRTPadToGraph=true`, the first position is duplicated to fill the batch, and only outputs for real positions are returned. Widening the execution width can cause numerical differences even for the same position. Because it uses additional VRAM, check both speed and memory usage, especially when multiple engines share the same GPU.

`CudaTF32` accepts `true` or `false` and rebuilds the model and cache when changed. Use `CudaTF32=false` and `TensorRT=false` for strict FP32 output comparison. Because the runtime's default precision may allow TF32, results can differ from CPU even with the same float32 inputs and outputs.

When processing `quit`, the engine signals the search to stop and waits up to 250 ms for workers.
Shutdown has a 500 ms deadline and attempts to flush stdout and stderr in the remaining time.
Reclamation of inference sessions and search trees is left to the OS. USI responses are flushed line by line.
Because USI does not require a response to `quit`, remaining output such as `bestmove` after receiving `quit` may be discarded.
On stdin EOF, the search is stopped and joined, and sessions are destroyed. On Unix, stdout and stderr are
flushed before calling `_exit` to bypass ORT's process-wide teardown.
Fatal errors detected before exit return a non-zero exit code.

### Turn-Start Diagnostics

With `DebugMessage=true`, a single `info string turn_start` line is emitted right before `bestmove` of a main search. `mode` is `go` for a normal search, `ponder_hit` or `ponder_miss` for a normal ponder hit/miss, and `stochastic_hit` or `stochastic_miss` for stochastic pondering. A miss is emitted when stopping an old ponder and running the next `go`. This line is not emitted when only the ponder search ends.

```text
info string turn_start mode=stochastic_miss ponder_go_us=-50000 ponderhit_us=- stop_us=0 position_us=100 go_us=120 stop_notified_us=90 old_inference_ready_us=410 old_apply_us=455 join_us=500 root_prepare_us=580 root_ready_us=850 first_leaf_us=930 first_submit_us=1000 first_ready_us=1400 root_transition_us=12 inherited_visits=72 go_wait_us=380 go_prepare_us=350 start_to_ready_us=1280 old_inference_wait_us=320 search_stop_us=- inference_status=ok old_inference_status=ok
```

Timestamps are relative values in microseconds obtained from a monotonic clock. The origin is receipt of `go` for a normal search, `ponderhit` for a hit, and the preceding `stop` for a miss. For a miss where `stop` was omitted, `go` is the origin. Timestamps before the origin are shown as negative values, and fields with no corresponding event are shown as `-`.

| Field | Description |
| --- | --- |
| `ponder_go_us`, `ponderhit_us`, `stop_us`, `position_us`, `go_us` | Receipt times of each input. `position_us` is recorded on turns that involve joining an old search |
| `stop_notified_us`, `old_inference_ready_us`, `old_apply_us`, `join_us` | Stop notification to the old search, completion of the last inference and last tree result application after notification, and joining of the old search thread |
| `root_prepare_us`, `root_ready_us` | Start of history matching/tree preparation and root finalization |
| `first_leaf_us`, `first_submit_us`, `first_ready_us` | Start of first leaf selection, time when the first new inference was submitted, and time when that inference succeeded. The boundary is right before calling the evaluator (including input generation inside the evaluator) for synchronous scalar inference, and right before submitting to the channel for slots. Inference timestamps are not populated on cache hits |
| `root_transition_us`, `inherited_visits` | Time spent finalizing the shared tree's root and handing off the old root to the reclamation thread, and the inherited visit count of the finalized root |
| `go_wait_us`, `go_prepare_us` | Time spent waiting to join any old search remaining when `go` (or `ponderhit` on a hit) was received, and preparation time from the later of receipt/join until root finalization |
| `start_to_ready_us` | Time from receipt of `go` (or `ponderhit` on a hit) until completion of the first submitted inference |
| `old_inference_wait_us` | Time from stop notification to completion of the old search's last inference. `0` if no inference completed after stop in a measured old search |
| `inference_status`, `old_inference_status` | For the main search and old search respectively: `failed` if any inference submission or execution failed, `ok` if all succeeded, or `-` if no inference was submitted |
| `search_stop_us` | Receipt time of the `stop` that ended the main search emitting this line |
