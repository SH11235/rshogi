<!-- i18n-source: bb249d649137440055ed2b03d524ca509bf1fa28 -->
[日本語](analysis-session.md) | [English](analysis-session.en.md) | **简体中文** | [繁體中文](analysis-session.zh-TW.md)

# 内存中的局面分析会话

`rshogi_core::search::AnalysisSession` 使用与常规对局 `Search::go` 不同的生命周期来保持搜索状态。
搜索设置在创建会话时固定，恢复时只需传入追加预算。待分析的局面和 MultiPV 可通过 `set_position` 更改。

```rust,no_run
use rshogi_core::{position::Position, search::{AnalysisBudget, AnalysisSession, Search, SearchInfo}};
let mut position = Position::new();
position.set_hirate();
let mut search = Search::new_with_eval_hash(128, 16);
search.set_num_threads(4);
let mut session = AnalysisSession::new(search, position, 3)?;
let first = session.prepare(AnalysisBudget::Time(10_000))?;
// 将 first 暴露给 host 后再调用 run。可从其他线程通过 first.pause() 停止。
let finished = session.run(&first, Some(|info: &SearchInfo| println!("{}", info.depth)))?;
if finished.resumable {
    let next = session.prepare(AnalysisBudget::Time(10_000))?;
    let continued = session.run(&next, None::<fn(&SearchInfo)>)?;
    assert_eq!(continued.total_nodes, finished.total_nodes + continued.result.nodes);
}
# Ok::<(), rshogi_core::search::AnalysisError>(())
```

- 在对外暴露执行前调用 `prepare`。`prepare` 返回后发出的停止请求不会被 `run` 清除。
- `pause` 仅受理停止请求，停止完成需通过 `run` 返回来确认。所有 helper 结束后才会返回。
- 旧句柄无法停止新的执行。来自其他会话的句柄以及已消费的执行也会被拒绝。
- 支持 `Unlimited`、以追加毫秒数指定的 `Time` 以及所有 worker 合计的追加 `Nodes`。`Depth` 是按绝对深度设定的开发与验证用上限。
- 节点预算在每次停止检查时共享各 worker 的增量。受检查间隔和并行停止的影响，不会严格一致，可能会超出预算。
- 各 worker 从自身已完成深度 + 1 开始恢复。被中断迭代的根节点结果会回退至上次完成时的状态，但 TT 和历史表会保留。
- 显示和最终结果均以 main 为基准。分析中不使用常规对局的 best-thread 选择，也不执行最终 info 的重新输出。
- 如果没有完成新的迭代，则不会重新发送 info。上次的结果通过 `AnalysisFinished.result` 返回，本次/累计消耗通过专用字段返回。
- `worker_depths` 按逻辑 ID 顺序记录执行前后的完成深度。main 的 ID 为 0。可用于调试时查看各 helper 的深度差异。
- 更改评估函数、系数或评估设置会使会话失效。禁止并发执行模型设置与搜索（遵循现有的全局评估状态互斥约定）。
- 目标局面和 MultiPV 可通过 `set_position` 更改。由于保留了 TT、评估缓存和历史表，在相近局面之间来回切换时，之前搜索得到的值和着法顺序仍能发挥作用。靠近根节点的着法历史 `low_ply_history` 会在首次执行时照常初始化。上一个局面的搜索无法继续恢复，上一个局面的停止句柄不会影响下一次 `prepare` 及之后的执行，执行 ID 则继续递增分配。若评估函数发生变化，则会清空 TT、评估缓存和历史表。发生 `RunFailed` 后不再接受调用，需使用新的 `Search` 重新创建会话。由于 TT 的键仅包含局面，以根节点行棋方为基准的和棋分值与距离和棋的手数会沿用上一个局面的条件（与对局中手数推进后仍继续使用 TT 的处理方式相同）。
- 更改其他设置时需要创建新会话。`into_search` 会放弃所持状态并返回搜索器。新会话会清空之前的 TT、评估缓存和历史表。
- native 端的搜索/回调 panic 会停止 helper，并以 `RunFailed` 使会话失效。Wasm 的 abort 无法在 Rust 侧恢复，因此需由 host 销毁 Worker 组。

## Wasm 的停止控制

`AnalysisRunHandle::control_address()` 返回专用 `AtomicU32` 的字节地址。共享 memory 的 host 通过
`Atomics.compareExchange(view, index, runId, runId | 1)` 触发停止。
仅靠常规的 Worker 消息无法在同步搜索期间处理停止。

地址仅在句柄存活期间有效。句柄释放后不得使用缓存的 view/地址。
内存扩容后需重新创建 view。应核对应用的 session ID 和 run ID 以丢弃旧的 cancel。
不得在非共享构建中显示支持协作停止和 resume。

Wasm helper 并非从物理线程的 TLS 获取 Box，而是从与逻辑 worker ID 对应的专属 slot 中获取，
并在结束时归还。搜索期间不持有 slot 的 Mutex。

此 API 不包含将检查点保存到文件及从文件恢复的功能。
