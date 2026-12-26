<!-- i18n-source: 9eda885bd5061e7856031ae03f0f82e2ee5303d5 -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-core

这是一个用 Rust 编写的将棋引擎库，提供局面表示、基于位棋盘的合法着法生成、NNUE 评估、包含 Null Move / Futility / LMR 等剪枝的 Alpha-Beta 搜索、无锁置换表、时间管理以及基于 Lazy SMP 的并行搜索。NNUE 支持 HalfKP / HalfKA 系列与 LayerStacks，默认的 `edition-universal` 会根据模型选择相应配置。

## 添加依赖

```toml
[dependencies]
rshogi-core = "0.11"
```

需要 Rust 1.95 及以上版本。从 0.10 系列升级时，请查看 [CHANGELOG](https://github.com/SH11235/rshogi/blob/main/CHANGELOG.md) 中的“rshogi-core 0.11.0 / 库用户迁移”。

## 最小搜索示例

搜索前请加载 NNUE，或显式启用 Material 评估。
下面的示例不使用额外的模型文件，通过 Material 评估将无让子的初始局面搜索至深度 4。
如果两者均未设置就直接进行评估，将会触发 panic。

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

`Search::new_with_eval_hash` 的参数依次为置换表和评估缓存的大小（单位：MB）。
可以通过 `limits.nodes` 指定所有搜索线程的总节点数，通过 `limits.movetime` 指定固定的思考时间（单位：毫秒）；通过 `search.set_num_threads(4)` 可以修改搜索线程数。

在 `limits.search_moves` 中指定要搜索的着法时，合法的不升变着法也会纳入候选。
请使用 `Position::to_move` 将着法规范化为与当前局面对应的格式。
若指定为空，则使用常规搜索的着法生成方式。

## 使用 NNUE

模型文件需放置在仓库外的共享数据目录 `$SHOGI_DATA/nnue/` 中。
使用 NNUE 时，请替换上例中的 Material 设置，在开始搜索前执行以下初始化：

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

`init_nnue` 用于设置进程内共享的模型。若此前启用了 Material 评估，请调用 `disable_material()` 将其禁用。请在开始搜索前完成模型和评估设置。
使用 LayerStacks 时，还需设置与模型匹配的 bucket 分配方式，并按需设置进度系数。
支持的格式、维度与 routing 请参阅 [NNUE 支持一览表](https://github.com/SH11235/rshogi/blob/main/docs/nnue-supported-architectures.md)，固定 edition 的选择方法请参阅 [构建指南](https://github.com/SH11235/rshogi/blob/main/docs/build.md)。

### 加载错误

`NNUENetwork::read` 需要 `Read + Seek`，而 LayerStacks FT 的 `read_leb128` 仅需 `Read` 即可使用。
LEB128 块会根据实际读取到的字节数分配缓冲区，并在为权重分配内存前校验元素数量。
在默认的 universal edition 中，未压缩的动态权重数组也会在分配内存前将所需字节数与输入的剩余长度进行比对。
如果这些输入在中途被截断或元素数量不匹配，则会返回 `io::Error`。
若这些权重或压缩缓冲区的内存分配失败，在可获取时将返回 `ErrorKind::OutOfMemory`。
压缩块的大小上限为 2 GiB。

## 只读局面

`position::StaticPosition` 可根据 SFEN，或根据棋盘、持驹与行棋方，创建经过棋子数量检查的只读局面。
支持读取 key、规范的 SFEN、棋盘上的棋子、持驹、行棋方、玉将位置以及是否处于将军状态。
由于不初始化全格攻击统计、NNUE 棋子表和子力值，因此可用于为大量开局库局面建立索引，也可用于表示格式校验。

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

`StaticPosition` 不公开执行着法与评估的 API，也不提供对 `Position` 的引用。
`into_position()` 会完整初始化攻击统计、NNUE 棋子表、子力值等数据，然后返回常规的 `Position`。
`Position::set_sfen` / `set_from_parts` 同样会构建完整的局面。

## LayerStacks 的 progress 系数

`nnue::get_layer_stack_progress_kpabs_weights()` 返回拥有所有权的 `ProgressKpAbsWeights`。
可以将 `&weights` 作为 `&[f32]` 传递。即使重新设置或 reset 系数，已获取的快照依然有效，并一直保留至最后一个所有者被销毁。

系数会在创建或 reset 时同步到搜索栈，搜索期间直接引用栈中保存的系数。
固定 edition 和运行时维度版的 `NNUEEvaluator` 也会在 reset 前保持相同的 f32 系数。
`refresh()` 仅重新计算累加器，不会更新系数快照。

不接收搜索栈的底层 API `NetworkLayerStacks::evaluate()` 和 `evaluate_with_diagnostics()` 会在每次评估时获取全局设置的快照。如果需要将系数的生命周期绑定到评估器上，请使用 `NNUEEvaluator`。

## 许可证与参考

GPL-3.0-or-later License。
本 crate 参考了将棋引擎 [YaneuraOu](https://github.com/yaneurao/YaneuraOu) 以及国际象棋引擎 [Stockfish](https://github.com/official-stockfish/Stockfish)。
