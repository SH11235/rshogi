<!-- i18n-source: 18e57894cbfede8af62398773da3efda9a9ddfdc -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-mcts

基于 `rshogi-core` 棋盘和 `rshogi-dl::Evaluator` 的 MCTS。推理会根据 evaluator 以同步或多槽位方式执行。没有 GPU 的 evaluator 也可使用。

通过 `Search::new(Config)` 创建搜索器。调用 `Search::run` 时传入局面、从起始局面开始的 `History`、evaluator、时间与 simulation 上限以及停止标志。运行结束时，即使发生推理错误，也会恢复输入局面和历史记录。默认情况下，每次 run 都会重建搜索树。如需继承子树，请在每次 run 之前调用 `Search::reuse_for_next_run(generation)`，并在评估器、推理配置变更或对局边界处更新世代。搜索上限和返回结果中的访问次数统计的是该次 run 的新增访问次数。如果一并调用 `set_next_run_root_visit_limit`，可以仅对下一次 run 限制包含继承部分在内的根节点已完成访问次数。

对合法着法的 logits 应用 temperature 并归一化，然后按 `Q + cpuct * prior * sqrt(parent visits) / (1 + edge visits)` 进行选择。未访问着法的 Q 为 0.5，同分时保持合法着法的生成顺序。value 表示当前行棋方的胜率，向父节点 backup 时使用 `1-value`。

访问次数为已完成的 simulation 次数。默认情况下，根节点的首次评估也计为一次。启用 `outgoing_visit_stats` 后，节点的访问次数和胜率总和仅计入从该节点走棋后的结果。根节点报告的新增访问次数为根节点各条边的新增访问次数之和，选择时 FPU 与 Q 的分母也会计入虚拟访问。NN 评估次数会单独返回。最佳着法会优先选择确定胜、避开确定负，其余情况依次按访问次数和 prior 选择。访问次数为 0 时返回第一个合法着法。即使 root 在内部被判定为和棋或按历史记录判胜，只要存在合法着法就会返回 fallback。在 Try 规则下，会返回能够获胜的玉将移动着法。

`History` 会在起始局面之后的全部走法中判定四次相同局面和连续将军。`twofold_repetition` 将范围限定在包含搜索根节点在内的最近 16 手内，并检查从最近一次相同局面到当前为止的将军情况。`Config::hand_repetition` 的持驹优劣判定会在非根节点上检查包含根节点之前对局历史在内的最近 16 手。该项默认禁用，可选择仅用于叶节点的值，或作为确定胜负传递给父节点。

在 `history_window_repetition` 中，非根叶节点会先检查手数上限，再以 2 手为步长检查 4~16 手前的局面（包括根节点之前）。以最先匹配的局面或持驹优劣确定终局。短手数将死判定和 df-pn 的证明验证也使用相同的终局判定。通过这种方式确定结果的叶节点也可以随子树一起继承。串行搜索中的 `move_path_subtree_reuse` 会解除 arena 半容量的限制。串行搜索中，搜索准备阶段的压缩重排最多分配常规搜索预算的一半。压缩重排被中止的树会被丢弃，并利用剩余时间搜索新树。在该模式的串行搜索中，arena 不足的树不会延续到下一次 run。

`draw_value_mode` 用于选择和棋的价值模式：固定 0.5（`Fixed`）、按上一步走棋方（`Mover`）或按根节点行棋方（`Root`）。在 `Mover` 模式下，不会将和棋作为确定结果传递给父节点，而是以导致和棋的走棋方的设定值为起点，每回溯一手取补数向上返回。当根节点本身就是千日手时，报告根节点行棋方的设定值。

当 arena 达到上限时，返回已完成的搜索结果。达到最大深度时使用已获得的静态 value，达到总手数上限时判为和棋。由于正在执行的 backend 的 forward 无法强制中断，停止响应也会取决于单次推理的耗时。

配置项 `leaf_dfpn_nodes_limit`（默认为 0，即禁用）用于指定单个未展开叶节点所使用的 df-pn 节点数。无论是在叶节点证明了无强制将死，还是达到节点数上限，都会继续常规推理，且子树会继承判定类型以及达到上限时的预算。由于叶节点的 df-pn 在收集批次期间串行运行，增大节点上限会延长收集所需时间。

无论是根节点还是叶节点，一旦 df-pn 证明了将死，就会使用置换表选择攻方着法，并验证守方的全部合法应手直至将死。在每条分支中都会检查包含对局历史在内的千日手（含连续将军）、手数上限、入玉宣言与 Try 规则，以及搜索内的两次相同局面和持驹优劣（在各自启用时）。验证上限为根节点 16,384 个节点、叶节点 256 个节点。如果分支恢复失败、按对局规则将死不成立，或未能在节点预算和时限内完成验证，则使用 MCTS 搜索。采用的将死手数为已验证分支中的最长手数。

配置项 `leaf_mate_plies`（默认为 0，即禁用）用于指定非根未展开叶节点在推理前检查的将死手数上限。可指定 1、3、5。它会沿攻方的将军与守方的全部合法应手展开，并在所有证明将死的分支上检查对局规则。如果攻方正被将军，则会检查解除将军的合法反将军。在未被将军且剩余 1 手的局面中，由于使用基于近距离将军的 `mate_1ply`，可能会漏掉远距离将军等部分将死。已完成的判定结果会保留在节点中，因此即使再次到达曾取消推理的叶节点，也不会重复执行短手数判定。如果同时启用了叶节点 df-pn，则会对短手数判定未找到将死的叶节点使用 df-pn。

在 5 手判定中，对于距离手数上限还有 5 手及以上的局面，会通过 64 bit 的局面键复用那些不依赖对局历史、仅凭棋盘上的应手即可反证的结果。槽位数量为 524,288，条目总计 4 MiB。在共享树中，所有 worker 共用搜索器的同一张表。发生相同键冲突时，可能会漏掉将死。

守方会先检查玉将的移动，在需要时再生成吃掉将军棋子的着法和合驹。将死搜索过程中的走棋会更新对局规则所需的棋盘、持驹和历史记录，并省略 NNUE 评估用棋子列表和攻击范围图的更新。

要在 CPU 上测量短手数判定，请运行 `cargo run -j 4 --release -p rshogi-mcts --example short_mate_bench`。默认输入为 3 个中盘局面。附加 `-- --stdin --derived --history-window-rules --iterations 100 < /path/to/positions.sfen` 后，会读取每行 1 个局面的 SFEN，并一并检查沿合法着法推进 2~6 手后的局面。`--history-window-rules` 会检查 4~16 手前的重复局面与持驹优劣，并将手数上限设为 100000。派生局面会将途中的走棋保留在历史记录中。将死的首着和手数输出至标准输出，调用次数和平均耗时输出至标准错误输出。测量范围为短手数判定，不包含 MCTS 和反证缓存。使用 `--positions-only` 可将相同的输入局面以 SFEN 格式输出。

## 叶节点批处理

可以通过 `Config { batch_size: 16, ..Config::default() }` 指定合并叶节点的数量上限（1~1024）。如果使用默认值 1，或 evaluator 未同时声明输入格式和 `encoded_batch_capacity`，则会使用原有的 scalar loop。如果后端的最大容量更小，则上限会限制在该容量以内。在 Rust 中通过指定全部字段来构造 `Config` 时，请加上 `batch_size: 1, max_batch_rows: 0`。

`max_batch_rows` 限制每次推理的输入行数，含预读，不含补齐行。0 表示禁用。启用时要求 `batch_size ≥ 2` 且 `prefetch_rows < max_batch_rows ≤ batch_size`。开启 `discard_pending_leaf_collisions` 后，`batch_size` 限制尝试次数，`max_batch_rows` 限制输入行数。

批处理会对每个叶节点执行 undo / truncate，以复用同一个局面与历史记录。它会预留未完成的叶节点，并在已完成访问次数之外另行维护一个整数 inflight。PUCT 中的 Q 仅使用已完成部分的平均值，而搜索项则通过 `sqrt(parent visits + parent inflight)` 和 `1 + edge visits + edge inflight` 计入预留次数。同一个未展开节点不会被重复预留；如果所有分支都被预留占满，则会立即处理当前的部分批次。根节点的首次评估会单独执行。在默认设置下，遇到终局、结果已确定或达到深度上限的叶节点时，也会处理部分批次。

在串行搜索中，还会预留将来要添加的合法着法边的容量。默认情况下，会在全部输出检查完毕后，按选择顺序进行展开和 backup。若启用 `immediate_known_leaves`，遇到终局、结果已确定或达到深度上限的叶节点时会即时写回结果并选择下一个叶节点；若启用 `immediate_cache_hits`，命中 NN 缓存的叶节点也会即时写回结果并选择下一个叶节点。如果即时写回使根节点的结果确定，就会释放剩余的预留并结束搜索。上限按已完成部分与预留部分的总和来控制，而结果的 visits 中只报告已完成部分。在 `discard_pending_leaf_collisions` 模式下，搜索也会向下进入等待推理的叶节点，并丢弃发生冲突的路径。虚拟访问会一直保留到该批次推理完成，并计入 Q 的分母。冲突、即时写回的已知叶节点以及缓存命中，都会各自计为收集宽度中的 1 次尝试。已完成访问次数的预算不包含因冲突而被丢弃的部分。停止标志与时间上限会在收集叶节点的过程中以及即将执行 forward 前进行检查。尚未开始的部分会释放预留并丢弃；已经开始的 forward 则会在完成后检查全部输出并写回结果。forward 本身不会被强制中断。

`batch_workspace_bytes()` 返回独立于搜索树的批处理工作区字节数。在串行搜索中，包含输入与输出、路径、合法着法、预留元数据，以及按节点与边最大容量分配的 inflight 数组。在共享搜索中，返回在多次搜索之间保留的推理缓冲区容量。分配器的管理区域以及 evaluator 自身的批处理和缓存区域不计在内。

批处理的选择顺序可能与 scalar 模式不同。请将吞吐量的提升与搜索质量、棋力分开比较。

### 共享树搜索

当 `Config::threads` 为 2~8 时，每个节点的边会存放在连续数组中。子节点的所有权槽位存放在与边使用相同下标的另一个数组中，并在创建第一个子节点时分配。该数组也计入共享树的内存上限。工作线程仅在搜索期间借用共享树。复用子树时，会在搜索入口处校验起始局面、走棋序列和世代，将选中的子节点切换为新的根节点，并继承访问统计与证明信息。在判定显式指定的 `reuse_subtree_max_nodes` 和 `batch_tree_percent` 时，会统计候选节点数，直至达到所需数量。

不再使用的树会移交给释放线程。`Search::clear_shared_tree()` 以及销毁搜索器时也会使用相同的回收流程。发生推理错误或停止后会保留已完成的统计信息；若搜索工作线程或进度回调发生 panic，则会在线程汇合后丢弃整棵树。如果要依次重建多个搜索器并共用同一个回收目标，请将同一个 `SharedTreeMemory` 传入 `Search::new_with_shared_tree_memory`。销毁搜索器后，可以通过 `SharedTreeMemory::drain()` 等待回收完成。将最后一个句柄传入 `shutdown()` 后，会关闭队列并等待释放线程退出。

在共享搜索中，`tree_memory_mb` 表示当前活跃与等待释放的节点和边的总内存上限（MiB）。设为 0 时使用物理内存的一半；如果识别到的 Linux cgroup 限制更小，则取该限制的一半；如果无法获取内存容量，则为 4096 MiB。在串行搜索中，该项用于指定 arena 的容量，设为 0 时为 4096 MiB。在共享树达到上限的那一步，会停止展开并返回已完成的搜索结果。可以通过 `SearchResult::shared_memory_limit` 和 `Search::shared_tree_memory_stats()` 查看停止原因、已分配字节数和待释放情况。在串行搜索中，由 `memory_full` 和 `hashfull` 报告 arena 的状态。

### 不使用 GPU 的固定访问次数基准测试

`dl_search_bench` 以固定访问次数或外部停止的方式测量 DL USI 的搜索性能。`default` 使用 USI 的默认搜索配置；`dual-slot-batch` 使用批处理宽度 128、2 个推理槽位、951 MiB 的 FullPolicy 缓存以及叶节点的 5 手将死判定。USI 侧的根节点 df-pn 与显示处理不在测量范围内。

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

参数依次为配置名称、访问次数上限、每个局面的重复次数。之后可以指定内置局面名称（`hirate`、`middle`、`tactical`、`drops`），或通过 `--positions` 指定每行一条 SFEN 的文件。省略 `--model` 时，会根据 basic 输入返回确定性的值与 logits。指定 `--model` 时会使用 CPU 版 ONNX Runtime，并一并执行推理、输出检查和拷贝。使用该选项需要在构建时加上 `--features onnx`。

在测量每个局面之前，会先执行 1 次访问以准备工作区。每次都会重新创建搜索树，而缓存会在进程内保留，因此请按相同的局面顺序和重复次数进行比较。`--threads` 表示搜索工作线程数，`--worker-batches` 表示共享树中每个工作线程持有的批次数（1~2，默认值为 2），`--slots` 表示推理槽位数，`--cache-mib` 表示缓存上限，`--prefetch-rows` 表示共享树中每个批次为预读保留的行数（默认值为 0）。`--delay-ms` 表示单次模拟推理的耗时，其中包含预测值的生成时间（若生成耗时已超过该值则不再等待）。`--stop-ms` 会在指定时间后请求停止，并在 `stop_ms` 中显示直至搜索返回所经过的时间。可通过 `--progress-ms` 设置搜索过程中主要变例的生成间隔。
`visits/s` 包含推理等待与收尾处理时间。Linux 下的 `process_cpu_us/visit` 是包含搜索与推理在内的全部线程的 CPU 时间。冲突次数、锁等待次数和锁等待总时长会输出在同一行中；共享树的提交等待以及从完成通知到回收的每批次平均耗时则会输出在 `handoff` 行中。同一行的 `max_pending_leaves` 表示需要推理且尚未写回结果的叶节点最大数量（包含收集中的叶节点），`prefetched_rows` 表示加入推理的预读行数。为了进行这项测量，基准测试会对每个叶节点更新一个共享计数器。可通过 `cache_hits`、`nn_rows`、`nn_batches` 查看缓存使用情况，以及传给后端的行数和调用次数。可通过 `--tree-mib` 指定树的容量；在共享搜索中，`shared_tree` 行会输出当前活跃与等待回收的字节数、最早一项的等待回收时长，以及是否因达到上限而停止。最佳着法、胜率的位串、PV 以及根节点的全部访问分布会输出在 `result` 行中。

串行批处理搜索在创建工作区时，会按树的上限预先分配访问预留和 blocked 标志所需的容量。无论是同步批处理还是多推理槽位，都会对实际新增的节点与边范围依次进行初始化。`batch_workspace_bytes()` 包含这部分预留容量。
