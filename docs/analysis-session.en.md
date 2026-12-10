<!-- i18n-source: bb249d649137440055ed2b03d524ca509bf1fa28 -->
[日本語](analysis-session.md) | **English** | [简体中文](analysis-session.zh-CN.md) | [繁體中文](analysis-session.zh-TW.md)

# In-Memory Position Analysis Session

`rshogi_core::search::AnalysisSession` retains search state under a separate lifecycle from `Search::go` used in normal games.
Search settings are fixed when creating a session, and only an additional budget is passed when resuming. The position to analyze and MultiPV can be changed with `set_position`.

```rust,no_run
use rshogi_core::{position::Position, search::{AnalysisBudget, AnalysisSession, Search, SearchInfo}};
let mut position = Position::new();
position.set_hirate();
let mut search = Search::new_with_eval_hash(128, 16);
search.set_num_threads(4);
let mut session = AnalysisSession::new(search, position, 3)?;
let first = session.prepare(AnalysisBudget::Time(10_000))?;
// Expose first to the host before calling run. It can be stopped from another thread via first.pause().
let finished = session.run(&first, Some(|info: &SearchInfo| println!("{}", info.depth)))?;
if finished.resumable {
    let next = session.prepare(AnalysisBudget::Time(10_000))?;
    let continued = session.run(&next, None::<fn(&SearchInfo)>)?;
    assert_eq!(continued.total_nodes, finished.total_nodes + continued.result.nodes);
}
# Ok::<(), rshogi_core::search::AnalysisError>(())
```

- Call `prepare` before exposing the run. `run` does not clear stop requests received after `prepare` returns.
- `pause` only accepts the request; completion of the stop is confirmed when `run` returns. It returns only after all helpers have exited.
- Old handles cannot stop new runs. Handles from other sessions and already consumed runs are also rejected.
- Supports `Unlimited`, `Time` in additional milliseconds, and `Nodes` in additional nodes across all workers combined. `Depth` is an absolute depth limit for development and verification.
- The node budget shares each worker's increment at every stop check. Due to the check interval and parallel stopping, the budget is not matched exactly and may be exceeded.
- Each worker resumes from its own completed depth + 1. Root results from an interrupted iteration are reverted to the previous completed iteration, while TT and history are preserved.
- Display and final results are based on main. Normal game best-thread selection and final info re-output are not used in analysis.
- If no new iteration completes, info is not re-emitted. The previous result is returned in `AnalysisFinished.result`, and the current/cumulative consumption is returned in dedicated fields.
- `worker_depths` holds the completed depths before and after execution in logical ID order. main is ID 0. This allows inspecting depth differences among helpers for debugging.
- Changes to the evaluation function, coefficients, or evaluation settings invalidate the session. Concurrent execution of model configuration and search is prohibited (following the existing exclusive-access contract for global evaluation state).
- The target position and MultiPV can be changed with `set_position`. Because TT, evaluation cache, and history are retained, moving back and forth between nearby positions benefits from previously searched values and move ordering. The near-root move history `low_ply_history` is initialized as usual on the first run. Continuation of the previous position cannot be resumed, stop handles from the previous position do not affect the next `prepare` or subsequent runs, and run IDs continue to increment sequentially. If the evaluation function has changed, TT, evaluation cache, and history are cleared. Calls are rejected after `RunFailed`, so recreate the session from a new `Search`. Because the TT key consists only of the position, the draw value relative to the root's side to move and the move count until a draw remain under the conditions of the previous position (the same behavior as continuing to reuse TT as moves advance during a game).
- Create a new session to change any other settings. `into_search` releases the retained state and returns the searcher. A new session clears the previous TT, evaluation cache, and history.
- A native search/callback panic stops the helpers and invalidates the session as `RunFailed`. Because a Wasm abort cannot be recovered on the Rust side, the host discards the Workers.

## Wasm Stop Control

`AnalysisRunHandle::control_address()` returns the byte offset of a dedicated `AtomicU32`. A host using shared memory stops the run with
`Atomics.compareExchange(view, index, runId, runId | 1)`.
Regular Worker messages alone cannot handle stopping during a synchronous search.

The address is valid only while the handle is alive. Do not use a cached view or address after the handle is released.
Recreate the view after memory growth. Match the application's session ID and run ID to discard stale cancellations.
Do not advertise cooperative stop or resume support for non-shared builds.

Wasm helpers receive their Box from an owned slot corresponding to their logical worker ID rather than from physical-thread TLS,
and return it on exit. The slot's Mutex is not held during search.

Saving and restoring checkpoints to/from files is not included in this API.
