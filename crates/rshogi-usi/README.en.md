<!-- i18n-source: 5cf83508deb6a4d126fd223cdd9ff16e316e6898 -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-usi

USI (Universal Shogi Interface) protocol implementation for the rshogi engine.

## Features

- **Full USI protocol support** - Compatible with GUI applications like ShogiGUI, Shogidokoro, etc.
- **NNUE evaluation** - High-quality position evaluation using neural networks
- **Configurable options** - Thread count, hash size, time management parameters
- **Cross-platform** - Works on Windows, macOS, and Linux

## Installation

```bash
cargo install rshogi-usi
```

Or build from source:

```bash
cargo build --release -p rshogi-usi
```

## Usage

Run the engine directly:

```bash
rshogi-usi
```

The engine will start in USI mode, waiting for commands from stdin.

`rshogi-usi --source-version` exits after printing the built source revision as a single line `source-version <version>`, without starting USI.
`book_mine tree` uses this to verify that searches on another machine run under the same conditions.

- The body of the revision is an ID combining the git tree / blob IDs at HEAD of the engine sources (`crates/rshogi-core`, `crates/rshogi-book`, `crates/rshogi-usi`, and the root `Cargo.toml` and `Cargo.lock`). Commits touching only tools or docs do not change it.
- If those sources have uncommitted changes (in tracked files), `-dirty` is appended.
- Among enabled features, all except those verified not to change search or evaluation results are appended after `+` in alphabetical order
  (determined in `crates/rshogi-core/build/result_features.rs` and `crates/rshogi-usi/build/source_version.rs`; new features are included by default).
- If git is unavailable or fails (e.g., rejected by `safe.directory`), or if the build is not run at the top level of the git working tree, it outputs `unknown`.
- CPU-targeted optimizations (target-cpu, SIMD, build profile) are not included in the revision.

When `isready` is received during a search, the engine replies with `readyok` without stopping the search. Clearing the TT / EvalHash and preparing models or the opening book are performed on `isready` while idle. Per the USI specification, send `setoption` after stopping the search, followed by `isready` to apply the settings.

### Time Management Diagnostic Log

Setting the environment variable `RUST_LOG=rshogi_core::search::time=trace` outputs diagnostic information for time management and iterative deepening to stderr. It is disabled by default and is never written to USI stdout.

```bash
RUST_LOG=rshogi_core::search::time=trace rshogi-usi 2> time-trace.log
```

`event=init` shows the input clocks and options along with the initial target (`optimum_ms`) and upper limit (`maximum_ms`).
`iteration_start` / `iteration_end` mark the start and end of an iteration on the main thread, where
`iteration_ms` is the time spent on the iteration, `aborted` indicates whether it was aborted, and `main_nodes` is the cumulative node count on the main thread.
`score_raw` is in internal evaluation units and is not necessarily on the same scale as USI score cp.
For an aborted iteration, `best_move` / `score_raw` may contain provisional values and do not necessarily match the final `bestmove`.

`factors` shows the evaluation drop (`falling_eval`), best move stability (`stability`), previous stability
(`previous_stability`), reduction factor (`reduction`), and extension factor from move-change count (`instability`).
`evaluation_reference` outputs the best evaluation score of the iteration, along with the previous-move average and past-iteration values used for evaluation drop, in internal units.
On the first search, the previous-move average is an unset sentinel value, so the evaluation-drop factor may hit its upper cap.
In `iteration_budget`, `target_ms` is the adjusted target time, and `nodes_effort` is 100000 times the cumulative node ratio of the best move. When spending the full byoyomi time, adjustment factors are not used, so `factors` is not emitted.

`deadline_request` is a request to schedule termination, where `reason` distinguishes exceeding the target (`target`), exceeding the upper limit (`maximum`),
node concentration (`nodes_effort`), and termination requested after ponderhit (`ponderhit`).
`deadline_ms` in `deadline` is the rounded scheduled end time, and `stop` records the stop decision triggered by that deadline, an iteration-boundary threshold, or similar conditions.
An external stop request is logged as `reason=external`; in embedded analysis sessions, exhaustion of the analysis budget is also logged under this reason.
The same request may be logged at multiple decision points.
If a request arrives during pondering, no deadline is created immediately; it is scheduled after a hit. Exceeding the target or upper limit does not imply immediate termination at that exact moment.

`elapsed_ms` and `deadline_ms` are measured from the start of go, while `effective_elapsed_ms` is elapsed time since ponderhit (or since the start of go before a hit).
For a normal go, both use the same baseline. The log records time-management decisions and does not classify every search termination (such as finding a checkmate). Because log output time is included in the search time, do not use runs with diagnostics enabled as a basis for speed comparisons.

### Setting a Position (`position`)

Set a position with `position startpos [moves ...]` or `position sfen <SFEN> [moves ...]`.
The engine validates the SFEN structure, piece inventory, and the syntax and legality of the entire move sequence, updating the position and game history only if everything succeeds.
If it detects an invalid SFEN, move syntax, movement/promotion/drop, a move leaving its own king in check, a pawn-drop mate, or similar errors,
it writes `info string Error parsing position: ...` to stdout, preserves the previous valid position, history, and
ponder position command, and accepts the next command.
The SFEN move count must be a positive integer and defaults to 1 when omitted. Trailing extra characters on a move also cause an error.
SFENs without kings or with reduced piece counts, such as those used in tsumeshogi, are also accepted. Each side may have 0 or 1 king;
SFENs with multiple kings of the same side are rejected. During move validation,
if the side to move has no king, check-evasion, king-movement, and pin constraints are not applied; if the opponent has no king, the pawn-drop mate constraint is not applied.
Piece movement, promotion, pieces in hand, nifu (two unpromoted pawns on the same file), no-further-moves constraints, and the prohibition on capturing an existing opponent king are still enforced.
Positions where the non-moving side's king is already in check on input are accepted, and the actual check state after each played move is recorded in the history.
A checking pawn drop is accepted only if the opponent has a legal reply that resolves all checks, including any pre-existing ones.

The finite pass-rights extension uses the form `position startpos [passrights <sente> <gote>] [moves ...]`,
and can also be specified after `sfen`. Explicit values must each be in the range 0–15, and both are required.
When `PassRights` is enabled, omitting them uses `InitialPassCount`; when disabled, the validated values are not applied.
`pass` / `0000` in `moves` is accepted only when pass rights are enabled, remaining pass rights are available, and the side to move is not in check.

### USI Options

| Option | Description | Default |
|--------|-------------|---------|
| `Threads` | Number of search threads (`go nodes N` limits the total across all threads) | 1 |
| `NumaPolicy` | `none` / `auto`. When set to `auto`, only if the CPUs available on Linux span two or more NUMA nodes, search threads are assigned to nodes proportionally to CPU count and pinned to each node's CPU set, and one copy of the NNUE weights is kept per node. Because the copies live in per-process private heap memory, extra memory of (weight size × number of nodes) is used, and placing weights in shared memory across processes does not reduce that overhead. The transposition table, EvalHash, and shared inter-thread history remain a single shared instance as before. On isready (after changes to `USI_Hash` or `Threads`), the transposition table is cleared and split into ranges proportional to the thread counts, each placed in its node's memory. With a single node or on non-Linux systems, it behaves identically to `none` and prints the reason via `info string`. Copies are rebuilt on isready (after changes to the evaluation function or Threads). If creating the copies fails, it prints the reason, falls back to `none` behavior, and stays disabled until `setoption name NumaPolicy value auto` is sent again. Because the copies hold identical values, evaluation scores do not differ from `none` | none |
| `USI_Hash` | Hash table size in MB | 256 |
| `EvalHash` | Evaluation hash size (MiB, 0 for an empty table) | 256 |
| `UseEvalHash` | Use the evaluation hash (false also skips allocating the `EvalHash` table) | false |
| `EvalHashLargePages` | Attempt Large Pages allocation for EvalHash (false uses a regular Vec allocation) | true |
| `NetworkDelay` | Network delay compensation (ms) | 0 |
| `NetworkDelay2` | Additional delay for uncertain situations | 0 |
| `NodesTime` | When non-zero, count 1 ms as N searched nodes and run time management (main time, byoyomi, increment) on node counts. The same position under the same clock gives the same move regardless of machine speed or load (single thread, cleared hash). The node budget is built from the time sent with the first `go` of a game; later `go` commands ignore the remaining time sent by the GUI (rebuilt on `usinewgame` and when the value changes). Keep the value well below the real NPS divided by 1000, or the GUI clock flags the engine. `go movetime` is also counted in nodes (stops after `movetime` × N nodes). `go ponder` searches and book moves are not charged and get no increment. The stop check runs every 512 nodes, and the `GameMateThreads` mate search is not used. Do not combine with the match tools' `--nps-scaling` (the clock would be corrected twice) or with `USI_Ponder` | 0 |
| `SoftStopVotePct` | When non-zero, in multi-threaded time-controlled searches each thread decides from its own best-move stability whether it has reached the target (soft) time, and the search stops once at least this percentage of threads (rounded up) agree (50 = majority). The main thread counts as one vote, and the hard (maximum) time limit is still judged by the main thread alone. Searches without searching helper threads (e.g. one thread), `go ponder`, `go rtime` and final-push byoyomi keep the main-thread-only decision. Native builds only. 0 = main thread only | 0 |
| `EvalFile` | NNUE model path | `eval/nn.bin` |
| `LS_BUCKET_MODE` | External routing configuration for LayerStacks: `progresskpabs`, `progresskpabsq16`, or `kingrank9` | Unset |
| `LS_PROGRESS_BUCKETS` | Number of buckets for progress routing (1–64; 0 means unset) | 0 |
| `LS_PROGRESS_COEFF` | File path for progress coefficients | Unset |
| `SPSAParamsFile` | File (`.params`) containing SPSA values for search and net. When `<auto>`, reads `spsa.params` in the same folder as the executable. Takes precedence over values baked into the build ([Build Guide](../../docs/build.en.md#embedding-spsa-parameters)). In builds with `fixed-search-params`, the search values cannot be changed | `<auto>` |
| `SPSA_*` | For tuning search constants. Not advertised in builds with baked-in values (setting via `setoption` is still accepted, except that builds with [`fixed-search-params`](../../docs/build.en.md#fixing-search-parameters-for-speed-fixed-search-params) do not apply values that differ from the baked-in ones) | Default value of each constant |
| `SPSA_NET_*` | LayerStacks net coefficient delta advertised by `--spsa-net-spec`. Not advertised in builds with baked-in values | 0 |
| `TreeSamplePpm` | Advertised only in builds with `--features search-tree-sample`. Probability, in parts per million (0-1000000), of sampling a position whose static evaluation was actually computed during search. Only quiet positions qualify: not in check, at least one quiet legal move, and no capture with positive SEE or promotion with SEE of 0 or more. 0 disables sampling. Only normal searches sample; `go mate` and book moves do not. One `go` keeps at most 524,288 samples and drops later ones first, so use at most about 16000 for a 100-million-node search. Only the main search thread samples | 0 |
| `TreeSampleOut` | Folder that receives the samples. Each process creates its own `tree-sample-<pid>-<time the file was created>.psv` and moves on to a new file once it reaches 256 MiB, so machines sharing one folder never write to the same file. The score in each 40-byte PSV record is the static evaluation computed by the evaluation function in use when the position was sampled (engine-internal units, side to move; 0 means no score, so an evaluation of exactly 0 is written as 1). Move and result are 0. Relabel the scores with [rescore_psv](../tools/docs/rescore_psv.md) before training. Each `go` prints `info string tree_sample written=… drawn=… accepted=… dropped_full=…` before `bestmove`; a non-zero `dropped_full` means `TreeSamplePpm` is too high. A failed write prints a warning, drops the samples and truncates the file back to its last good length; if that also fails it says so, stops writing, and the end of the file needs checking. A mounted network path (NFS, sshfs) works, but a stalled write also stalls `bestmove` and `stop`; writing locally and transferring closed files separately is safer. Nothing is sampled while `TreeSamplePpm` is 0 or this is unset | unset |
| `TreeSampleSeed` | Seed of the sampling RNG; every `go` gets a different sequence. 0 derives it per process from the time and pid; with a non-zero seed the same positions are sampled when the same positions are evaluated in the same order (parallel or time-limited searches do not guarantee that) | 0 |
| `MateHashMB` | Transposition table size (MB) for `go mate` (df-pn) | 64 |
| `MateThreads` | Number of threads used to solve a single position in `go mate`. All threads share the transposition table. The first 10,000 nodes are searched on 1 thread, switching to parallel if unresolved (easy positions are unaffected). With 2 or more threads, hard problems become faster (roughly 2–3x with 8 threads), but the node count becomes non-deterministic | 1 |
| `GameMateThreads` | Maximum number of threads used for mate search during normal games (0 to disable; native builds only) | 0 |
| `MateShortest` | How `go mate` finds the mating sequence: `Off` (normal: quickly determines whether checkmate exists; the sequence is not necessarily shortest), `Tsume` (shortest mating sequence under tsumeshogi rules: does not count futile interpositions and avoids leftover pieces at the same move count), `All` (shortest mating sequence across all replies: counts every interposition as a defender reply), `Estimate` (intended-line estimation: quickly estimates the tsumeshogi-rule solution line without proving it is shortest). See "Mate Search" below for details. Checkmate / no forced mate verdicts are identical across all modes; finding the shortest mating sequence takes additional time | Off |
| `MateRecapturableFutile` | With `MateShortest` set to `Tsume` or `Estimate`, also treat an interposition whose capturer can be recaptured as futile when it does not lengthen the mate. See "Shortest mating sequence" below for details | false |
| `MateMode` | Search strategy for `go mate`: `Speed` (speed-oriented, suited for mate-threat checks with many no-forced-mate positions: transposition table matches exact positions only and does not estimate initial child values), `Power` (solving-power-oriented: reuses entries across positions with different pieces in hand via proof/disproof pieces, estimates initial child pn/dn from the position, and counts attacker-side dn with WPNS. Reduces node counts on mating, long, and hard problems and solves more problems with a small transposition table, but is heavier per node and visits more nodes on no-forced-mate verdicts) | Power |
| `DeclarationThreads` | Number of threads for `go declaration`. Native builds only (this also applies to the other options below whose names contain `Declaration`) | 1 |
| `GameDeclarationThreads` | Maximum number of threads used for entering-king declaration search during normal games (0 to disable) | 0 |
| `DeclarationHashMB` | Approximate memory for the declaration search's transposition tables and proof records (MB). This is the total for all threads and is allocated separately from `USI_Hash`. The search history tables (about 90 MB per thread) are not included. Increase it together with `DeclarationThreads` | 256 |
| `DeclarationEvalFile` | Path to an NNUE model used only by the declaration search. When empty, the `EvalFile` network is used | empty |
| `DeclarationFvScale` | FV_SCALE for the `DeclarationEvalFile` network. 0 detects it automatically. The main search's `FV_SCALE` is not used | 0 |

`PassRights` / `InitialPassCount` / `PassMoveBonus` / `PassRightValueEarly` / `PassRightValueLate`
configure the optional finite pass-rights rule. The position and move generation support it in
every build, and `PassMoveBonus` always applies. The search adds the pass-rights term
(`PassRightValueEarly` / `PassRightValueLate`) and uses PASS in null-move pruning only when the
engine is built with the `search-pass-rules` feature (off by default, also in `cargo xtask build`
presets). Without it the engine prints a notice when `PassRights` is turned on.

`SPSA_NET_*` options are loaded from the model again and applied at the next `isready`,
`usinewgame`, or `go`; changing several options therefore causes one reload.

When a LayerStacks net exported by tatara with `--bucket-mode spec --bucket-spec <axes>` is
specified in `EvalFile`, it selects buckets according to the net's `ls_bucket=`.
There are 1–3 axes separated by `+`, with the leftmost axis as the most significant digit. The product of the bucket counts across axes
is at most 64 (at most 32 with PSQT) and must match the number of output buckets stored in the net.
For example, `ls_bucket=handmajor4+ownking:2/3/7+oppking:2/3/7` yields 64 buckets.
Leave `LS_BUCKET_MODE`, `LS_PROGRESS_BUCKETS`, and `LS_PROGRESS_COEFF` unset;
if any of them is set, `isready` returns an error.
For LayerStacks nets without `ls_bucket=`, specify the routing used during training via USI options.

### Option-Locking File (`engine_options.txt`)

Placing `engine_options.txt` in the same folder as the executable causes the engine to read it on every `isready`, applying and locking the listed options.
This is intended so that when distributing an evaluation function together with its settings, it can be loaded properly without configuring it in the GUI.

```text
# Write as "name value", "name=value", or "option name <name> type <type> default <value>" matching the usi response
EvalFile eval/nn.bin
FV_SCALE=14
LS_BUCKET_MODE progresskpabsq16
```

- Locked options cannot be changed by subsequent `setoption` commands (the engine outputs `info string ... setoption ignored`).
  The file always takes precedence over GUI settings. When `SPSA_*` options are locked, `SPSAParamsFile` and `spsa.params` cannot override them either.
  Builds with baked-in values do not advertise `SPSA_*` / `SPSA_NET_*` in `usi`, but they can still be locked via this file.
  Builds with `fixed-search-params` do not apply `SPSA_*` values that differ from the baked-in ones and print a warning instead (`SPSA_NET_*` can still be locked).
- Editing values in the file takes effect on the next `isready`. Even if you remove lines or delete the file, locks remain in effect until the engine is restarted.
- If the same name appears on multiple lines, the last line is used. Lines whose values do not match the type or range reported by `usi` are skipped with a warning (and are not locked).
- Relative paths for `EvalFile` / `DeclarationEvalFile` / `LS_PROGRESS_COEFF` / `SPSAParamsFile` / `BookDir` / `BookExploreFile` are resolved
  relative to the folder containing `engine_options.txt` (`BookFile` continues to be resolved relative to `BookDir`).
- Option names are case-insensitive. Unknown names and unparseable lines are skipped with `info string Warning`.
  Using `=` allows names containing spaces, such as `Skill Level=10`. Blank lines and lines starting with `#` or `//` are ignored.
- `engine_options.txt` is read from the same folder as the executable; it does not depend on the current working directory set by the GUI.
- It is also read when running via game or SPRT tools, taking precedence over `setoption` commands sent by the tool.
  `book_mine` / `book_extend` / `book_rescore` / `rescore_psv` / `spsa`, as well as `gensfen` (external engine), stop with an error if this file exists next to the engine, because condition fingerprints and input guards would no longer reflect the actual settings.

## Auxiliary mate search in normal games

With `Threads=2` and `GameMateThreads=1`, during a timed normal search when legal check candidates exist, up to 1 thread is allocated to mate search. At least 1 thread is always kept for the normal search. It does not start when `Threads=1`. The mate search uses `MateMode` and `MateHashMB`. Shortest mate is not required, and `MateThreads` and `MateShortest` apply to standard `go mate`.

Using the game history and the `MaxMovesToDraw` limit (set to `512` for a 512-move game), it verifies all of the opponent's legal replies and returns the mating move if a result is found within the time limit. If verification does not finish in time or the search is stopped, the result of the normal search is returned. Allocation is decided when the search for a move starts. Stale mate results remaining in the queue are never reflected in the played move of a subsequent search. It is used in games played with a time control and does not run for `ponder`, fixed depth / fixed nodes, MultiPV, or the try rule. The default value is `0`.

## Mate search (`go mate`)

Responds to the USI specification's `go mate` command using a df-pn mate search. This is a separate response from the normal search (`bestmove`).

```text
go mate <ms>      # with a time limit
go mate infinite      # until stop (go mate alone or 0 ms is the same)
```

| Response | Meaning |
|------|------|
| `checkmate <moves>` | A sequence of continuous checks by the side to move leading to checkmate (USI notation, space-separated). Not necessarily the shortest mating sequence (the solution line in shortest mating sequence mode) |
| `checkmate nomate` | No forced mate (every attacking move is a check, evaluated against all defending replies including interpositions and no-promotion moves) |
| `checkmate timeout` | Could not be determined (time limit or `stop`, search depth limit of 2048 plies (1024 plies in wasm), or failure to reconstruct the mating sequence). Does not mean no forced mate |
| `checkmate notimplemented` | Unsupported position (the defender (side not to move) has no king, or the side not to move is in check) |

- The problem is solved as "whether the side to move can deliver checkmate from the given position." The move sequence (game history) from `position ... moves ...` is ignored, and any sequence that returns to a previously visited position during search (including perpetual check) is treated as a failure for the attacker.
- Positions where the side to move is in check are also solved, starting from moves that get out of check while giving check (counter-checks).
- A pawn drop that causes pawn-drop mate is not a valid move for the attacker.
- Positions without the attacker's king (tsumeshogi) are also solved. The tsumeshogi convention of giving all remaining pieces to the defender as pieces in hand should be written as the defender's pieces in hand in SFEN.
- Position identity is determined by a 64-bit hash key.
- Outputs `info time <ms> nodes <n> nps <nps>` roughly every 1 second.
- To check for a mate threat (tsumero), send the position with the turn passed to the opponent (flipping the side to move in SFEN).
  Since the side to move cannot be flipped when the side to move is in check, the caller must exclude such positions.

### Shortest mating sequence (`MateShortest`)

Use `setoption name MateShortest value <Off|Tsume|All|Estimate>` to choose how the sequence returned by `checkmate <moves>` is computed.

| Value | Name | Sequence |
|---|---|---|
| `Off` (default) | Normal | Quickly checks whether mate exists. The sequence is not necessarily the shortest |
| `Tsume` | Shortest mating sequence (tsumeshogi rules) | After proving checkmate, finds the solution line under tsumeshogi rules (see below) |
| `All` | Shortest mating sequence (all replies) | After proving checkmate, finds the shortest mating sequence counting all replies—including interpositions—as defending moves. Does not compare leftover pieces in hand |
| `Estimate` | Intended-line estimation | After proving checkmate, estimates the solution line using the same futile-interposition counting as `Tsume` (see below). Not necessarily the shortest |

In shortest mating sequence modes (`Tsume` / `All`), the attacker delivers checkmate with continuous checks in the fewest plies, and the defender chooses the reply that holds out the longest.
`Tsume` additionally applies the following rules:

- Futile interpositions are not counted as defending moves. An interposition (including a drop or a distant interposition) is futile if the checking piece captures the interposed piece, the defender cannot recapture the checking piece, and returning the interposed piece to the defender's hand leaves a mate length no greater than that of a non-drop reply (or 0 if none exists). An interposition that merely inserts 2 plies for capturing it is a futile interposition; by default, an interposition whose capturer can be recaptured, or one that lengthens the mate after capture, is counted as a valid interposition.
  Moving interpositions are not treated as futile interpositions. At the final position of the sequence, only futile interpositions may remain for the defender.
- With `MateRecapturableFutile` set to `true` (default `false`), an interposition whose capturer can be recaptured is also futile if returning the interposed piece to the defender's hand leaves a position whose mate length (with the recapture available as a reply) is no greater than that of a non-drop reply. An interposition that lengthens the mate through the recapture, and a recapturable interposition when no non-drop reply exists, are still counted as valid interpositions. Use this setting to match problems whose stated length does not count interpositions that merely add 2 plies.
- Among defending replies with the same move count, the one that leaves no surplus pieces in hand for the attacker at the final checkmate position is chosen (the attacker likewise chooses a sequence among the shortest checks that leaves no surplus pieces in hand).

`Estimate` (intended-line estimation) caps the searches that `Tsume` uses to prove minimality (that no mate exists when shortened by 2 plies) with a per-move node budget (100,000 nodes). The attacker chooses the checking move that leads to the shortest mate it can find within the budget, and the defender chooses the reply that holds out the longest even after shortening within the budget. On long-mate problems it is orders of magnitude faster than `Tsume` and often produces the same sequence, though it is not guaranteed to be the solution line. If the attacker fails to shorten a mate completely, the sequence becomes longer than the solution line; if the defender picks a reply that actually gets mated faster, the sequence becomes shorter than the solution line. Smaller transposition tables (`MateHashMB`) make misses more likely. Leftover pieces in hand are not compared.

`Tsume` also runs intended-line estimation internally first, and then proves that checkmate exists at that length and does not exist 2 plies shorter (if the estimation is off, it falls back to proving by shortening 2 plies at a time as usual). The result is always the shortest mating sequence regardless of the estimation.

All of `Tsume`, `All`, and `Estimate` share the following behavior:

- Alternate solutions and equal-length variations are not reported (one sequence is returned). To check a `Tsume` sequence for alternate solutions, non-unique moves (hi-gentei), and equal-length variations, use `--check-work` in `mate_bench` ([usage](../tools/docs/mate_bench.md)).
- If the time limit or `stop` is reached before finding the sequence completes, `checkmate timeout` is returned (including while `Tsume` is still finishing futile-interposition checks and leftover-piece comparisons).
- During the sequence-finding phase, searches that prove minimality (such as `Tsume`'s proof that no mate exists 2 plies shorter) and searches that shorten mates during estimation (`Estimate` and the intermediate estimation in `Tsume`) run with `MateThreads` threads.
  The search that selects the sequence runs on 1 thread.

## Entering-king declaration search (`go declaration`)

Proves that the side to move can reach an entering-king declaration win (or checkmate) against every reply by the opponent.
Unlike `go mate`, which only considers consecutive checks, it also searches non-checking moves leading to a declaration. Native builds only.

```text
go declaration <ms>          # with a time limit
go declaration infinite      # until stop (go declaration alone or 0 ms is the same)
```

| Response | Meaning |
|------|------|
| `declaration <moves>` | Proven. The moves are in USI notation separated by spaces. The last one is `win` when the line ends in a declaration, or the mating move when it ends in checkmate. Not necessarily the shortest |
| `declaration notfound` | The attacking candidates were exhausted without a proof. This does not prove that no declaration win exists. Also returned when the game has already ended by repetition or by the `MaxMovesToDraw` limit |
| `declaration timeout` | No proof was found before the time limit or `stop` |
| `declaration notimplemented` | Unsupported rule or position (`EnteringKingRule` is not a point-based rule, both kings are not present, the side not to move is in check, or pass rights are enabled) |

- Attacking moves are narrowed down to candidates by reading with the evaluation function, while all legal replies are examined. The returned line has been checked by walking the proven win separately.
  Positions are identified by 64-bit hash keys.
- It uses the evaluation function, so send `isready` first.
- The declaration conditions follow `EnteringKingRule` and the move limit follows `MaxMovesToDraw`. The moves in `position ... moves ...` are used to avoid repetition.
- With multiple threads, the result and the line are not always the same for the same position.
- Prints `info time <ms> nodes <n> nps <nps>` about once per second.

### Declaration search in normal games

With `GameDeclarationThreads` set to 1 or more, up to that many of the `Threads` are given to the declaration search in timed games, only in positions close to a declaration.
At least 1 thread is always kept for the normal search, so it does not start when `Threads=1`. It can be combined with `GameMateThreads`; when threads are short, mate search takes them first.

It starts when the king of the side to move is in the enemy camp, at least 8 of its pieces are there, it is at most 5 points short, and the previous search scored the position as winning by 1500 or more.
If a proof is found in time, the normal search stops, the proven move is played, and `info string game declaration verified: ...` is printed. Otherwise the move of the normal search is played.
The proven win is reused on later moves. Send `position` with `startpos`, or an `sfen` whose move number is 1, followed by all moves of the game
(it does not start from a mid-game position because repetitions cannot be counted). It does not run for `ponder`, fixed depth / fixed nodes, `NodesTime`, or MultiPV.

### Dedicated evaluation function

With `DeclarationEvalFile`, only the declaration search uses a different network. The evaluation of the normal search does not change.

- The network must have an architecture that the build can load. Otherwise `isready` fails with an error.
- LayerStacks networks share the bucket settings such as `LS_BUCKET_MODE` with the main search. If the settings do not match, `isready` fails with an error.

## Allocation diagnostics

Build with `cargo build --profile production -p rshogi-usi --features allocation-stats`
(select your usual edition features when using a specialized engine). Each actual
search prints five `info string allocation_events` lines before any `bestmove` output
(also when a replacement `go` suppresses the previous search's `bestmove`). The feature
is disabled by default. The optional `tracking-allocator` dependency provides a
safe callback API over `System`. Its wrapper adds allocation metadata and handles
reallocation by allocating, copying and freeing. Use the normal build for timing:
the diagnostic build changes allocator behavior as well as adding counter overhead.

The reported interval starts immediately before `Search::go` and ends after it
returns, including helper searches. It excludes model loading, `position`, thread
creation in the USI layer, diagnostic printing, and `bestmove` formatting. Opening book
hits do not enter this interval and produce no allocation report.

| Phase | Allocation call sites |
|-------|-----------------------|
| `Setup` | Main thread `Search::go` outside the nested scopes, including final result assembly |
| `Iteration` | Main/helper iterative deepening, root list initialization and iteration bookkeeping |
| `Tree` | Main/helper root search and its descendants, including root/PV bookkeeping |
| `Output` | Public PV validation/copy and USI info callback, plus final info assembly |
| `Other` | Unscoped work anywhere in the process during the interval, including helper preparation and concurrent protocol input |

`allocated` and `deallocated` count callback events, not individual `System` API
operations. Zeroed allocation produces one allocation event; reallocation produces
an allocation event for the full new size and a deallocation event. `object_bytes`
sums requested object sizes, excluding wrapper metadata, not live memory or net
growth. These events are not directly comparable to direct allocator-operation
counts. Tracking starts at program entry; frees for allocations made before
tracking was enabled are not reported. Classification uses the phase of each call, so a free may
occur in a different phase from its allocation. Counters are process wide and
helper threads set their own scopes; concurrent searches in one process would
overlap. Native OS allocations bypassing Rust's global allocator are not counted.
The core feature only supplies scopes/counters: a library consumer must install
its own recording allocator. Compare fixed-depth searches with the same model,
options and thread count, and retain cold and warm searches separately.

## TT page allocation reporting

Page allocation status is output in the `message` field of the JSON following `info string`. For the TT on Windows,
if allocation with `MEM_LARGE_PAGES` succeeds, `Large Pages are used.` is displayed; if allocation is attempted and
falls back to regular pages, `Large Pages were attempted; fell back to regular pages (<reason>).`
is displayed. On Windows, the first report is emitted after applying settings on the initial `isready` and before `readyok`.

On Linux/Android, if the `MADV_HUGEPAGE` request succeeds,
`Huge-page hint requested; actual page backing is managed by the OS.` is displayed.
Requesting the hint does not guarantee actual huge-page backing.
Subsequently, a report is emitted when the page allocation type changes, and omitted if only the reason changes
within the same fallback type. When switching back from a hinted allocation to regular pages, `The TT now uses regular pages.`
is displayed.

`uses_large_pages()` / `Search::tt_uses_large_pages()` in core represent only explicit allocation on Windows.
Whether the hint request succeeded on Linux/Android can be checked with `huge_page_hint_requested()` /
`Search::tt_huge_page_hint_requested()`.

EvalHash uses the same format: on Windows it displays `EvalHash: Large Pages are used.` or
`EvalHash: Large Pages were attempted; fell back to regular pages (<reason>).`, and on Linux/Android it displays
`EvalHash: Huge-page hint requested; actual page backing is managed by the OS.`.
If it switches to regular pages without a hint or Large Pages request after page allocation has already been reported,
it displays `EvalHash: Regular pages are used.`. Reporting is omitted when `EvalHash=0` and the table is empty.

`EvalHashLargePages=false` and `true` can be switched within the same binary.
On Windows, if `EvalHashLargePages=false` from the start, Large Pages allocation is not attempted, regular pages are used,
and no allocation report is emitted. When changed, the cache is reallocated at its currently allocated size, and the setting is preserved across size changes.
The initial EvalHash is allocated before `readyok` on the first `isready`. If `isready` is omitted,
it is allocated immediately before the first `go`, and page allocation reporting on Windows takes effect from the first `isready`.
Large Pages on Windows use non-paged memory. At the default size, each process attempts to allocate
256 MiB for TT and 256 MiB for EvalHash, totaling 512 MiB in steady state.
When reallocating TT, the new TT is allocated before the old TT is freed, so the transient peak is old TT + new TT + EvalHash
(768 MiB at the default size). Multiple processes require the sum of each process's capacity.
When reallocating EvalHash, the old table is released before the new table is allocated.
The library's `EvalHash::new` / `Search::new` / `Search::new_with_eval_hash` default to regular pages and
request Large Pages only when explicitly specified. The default behavior of tools such as `rescore_psv` is unchanged.

## mimalloc (`mimalloc`)

`mimalloc` (disabled by default) replaces the engine binary's global allocator with
[mimalloc](https://github.com/microsoft/mimalloc).
Because `libmimalloc-sys` builds C source code, a C compiler is required to enable it.
`mimalloc` 0.1.52 / `libmimalloc-sys` 0.1.49 builds the mimalloc v3 series (3.3.2) by default.

```bash
# Build a preset edition with mimalloc added
# → Placed at engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc
```

See [`docs/build.md`](../../docs/build.en.md) for the `--features` specification and binary naming conventions.
If you do not use xtask, specify them directly to cargo.

```bash
cargo build --profile production -p rshogi-usi --no-default-features \
  --features edition-layerstacks-halfka_hm_merged-1536x15x32-none,mimalloc
```

In fixed-depth searches (MultiPV 1 and 3), we confirmed that nodes / score / bestmove / PV
match the default build. In time-limited searches, the reached depth can vary with speed differences.

Because `allocation-stats` also sets the global allocator, it cannot be specified at the same time.
It does not change the allocator of the library (`rshogi-core`).

In a 1-thread search-interval comparison on Windows / Ryzen 9 9950X3D2 switching only the allocator
within the same binary (the versions above, 4 positions × 5 seconds × 64 searches, repeated 4 times), NPS was +0.20 to +0.42%
and cycles/node was −0.19 to −0.36%. Multiple threads and other OSes have not been measured.

## License

GPL-3.0-or-later License

## References & Acknowledgements

This project draws inspiration from the shogi engine [YaneuraOu](https://github.com/yaneurao/YaneuraOu) and the chess engine [Stockfish](https://github.com/official-stockfish/Stockfish).
While influenced by their algorithm and evaluation ideas, its implementation and structure are original.
The df-pn mate search (`go mate`) takes inspiration from the design of [KomoringHeights](https://github.com/komori-n/KomoringHeights)
(local child expansion, TCA, and handling of path-dependent no forced mate).

### TT Write Diagnostics (`tt-write-stats`)

A diagnostic build with `--features tt-write-stats` outputs a single line of
`info string tt_write_events` at the end of a `go` command that actually ran a search. It does not output anything when search is skipped due to an opening book hit.
This is disabled in normal builds.
It reports the before-and-after search delta of `ProbeResult::write` across all workers sharing the TT.

- `attempts`: Number of store operations. Classifies the slot reloaded immediately before writing.
- `empty` / `same_key16` / `different_key16`: Empty, occupied with matching short key, or occupied with non-matching short key. Their sum is attempts.
- `payload_accepted` / `payload_retained`: Acceptance / retention of key/depth/gen/bound/value/eval other than move.
  Their sum is attempts. Re-accepting the same value is also counted in accepted.
- `same_key16_same_depth_accepted`: Acceptance on an occupied slot with the same short key and depth.
- `move_only_changed` / `unchanged`: Counts of whether move changed or did not change when the payload was retained.
  Their sum is payload_retained.

Because the short key is 16-bit, full key matches and collisions cannot be distinguished. Snapshots do not
read multiple items atomically at once. When using the core API, read after stopping writers and compare snapshots from the same TT using `since`.
`clear` / `resize` do not reset cumulative diagnostic counts. Deltas cannot be taken against values from another TT.
It cannot determine whether an entry was overwritten by a concurrent writer or how many entries actually remained stored until the end.
Because even shallow stores can be accepted under generation, Exact, or PV conditions, retained should not be treated simply as "shallow entry rejected".
Counting uses a fixed-size atomic array per TT, which incurs contention and additional cost on shared writes.
For speed comparisons, use a normal build with this feature disabled.
