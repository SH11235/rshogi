<!-- i18n-source: f308d18625d11da1bcb017a3c43caecaf02927dd -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# rshogi-book

`rshogi-book` 是用于读取文本开局库 `.db`（`YANEURAOU-DB2016`）和二进制开局库 `.ybb`（`YANE-BINBOOK-V1`），并在 root 局面中 probe 1 步开局库着法的 crate。在 USI 集成中，`rshogi-usi` 的 Book 相关选项会反映到 `BookOptions` 中。

## 开局库 probe 选项

| USI 选项 | 默认值 | 说明 |
| --- | --- | --- |
| `USI_OwnBook` | `true` | 使用开局库的总开关。设为 `false` 时不进行 probe。 |
| `BookFile` | `no_book` | 开局库文件名（`.db` 或 `.ybb`）。设为 `no_book` 或留空时不加载开局库。若指定的 `.db` 文件不存在，但存在同名的 `.ybb` 文件，则会读取后者（参见[下文](#二进制开局库-ybb)）。若同一目录下存在 `<名称>-000.db` 等优先开局库，会优先从中查询（参见[下文](#优先开局库)）。 |
| `BookExploreFile` | `<empty>`（空字符串，禁用） | 用于对指定局面的开局库着法进行等概率选择的 UTF-8 文件。 |
| `BookDir` | `book` | 用于解析相对路径 `BookFile` 的目录。 |
| `BookMoves` | `16` | 使用开局库直至该手数。 |
| `BookEvalDiff` | `30` | 仅保留与候选着法中最大 value 的差值在此范围内的着法。 |
| `BookEvalBlackLimit` | `0` | 先手方采用着法的 value 下限。 |
| `BookEvalWhiteLimit` | `-140` | 后手方采用着法的 value 下限。 |
| `BookDepthLimit` | `0` | 首选着法的 depth 下限。`0` 表示禁用。 |
| `BookEvalBlackDiff` / `BookEvalWhiteDiff` | `-1` | root 局面轮到先手 / 后手时的 `BookEvalDiff`。为 `-1` 时使用 `BookEvalDiff`。取值范围为 `-1`～`99999`。参见[下文](#先后手各自的评估值差与-depth-下限)。 |
| `BookDepthBlackLimit` / `BookDepthWhiteLimit` | `-1` | root 局面轮到先手 / 后手时的 `BookDepthLimit`。为 `-1` 时使用 `BookDepthLimit`。`0` 表示禁用。取值范围为 `-1`～`99999`。 |
| `NarrowBook` | `false` | 存在 count 信息时，排除出现率低于 10% 的着法。 |
| `BookSelectValue` | `false` | 从经过评估值过滤后保留的候选着法中选择 value 最大的着法。同值时的选择方式遵循 `BookValueTieBreak`。设为 `true` 时优先于 `NarrowBook` / `ConsiderBookMoveCount` / 等概率抽取。 |
| `BookValueTieBreak` | `count` | `BookSelectValue=true` 时同值着法的选择方式。`count`：按 count 降序 → USI 升序（与之前一致）。`depth`：按 depth 降序 → count 降序 → USI 升序。`random`：在最大值的着法中等概率选择。 |
| `ConsiderBookMoveCount` | `false` | 设为 `true` 时按 count 比例抽取；若所有 count 均为 0，则等概率抽取。 |
| `IgnoreBookPly` | `true` | 忽略 SFEN 中的手数来查询局面。默认情况下，会将不同手数的同一局面的候选着法合并查询。若开局库需要根据手数选择不同着法，请设为 `false`（此时仅在手数也一致时才命中；在开局前先走固定着法的赛事，或从中途局面开始的对局中，会因手数错位而无法命中）。 |
| `FlippedBook` | `true` | 未命中时，在先后手翻转局面（将棋盘旋转 180° 并互换先后手）中重新查询。 |
| `BookOnTheFly` | `false` | 设为 `true` 时不全量读取开局库，而是在每次 probe 时直接从文件中查询。适用于大型开局库。参见[下文](#不全量读取即可使用大型开局库-bookonthefly)。 |

选择顺序如下：依次进行合法性验证、`BookDepthLimit`、`BookEvalDiff` / value 下限过滤之后，再处理 `BookSelectValue`。`BookValueTieBreak` 仅应用于通过评估值过滤且达到最大值的着法，且优先于 `NarrowBook` / `ConsiderBookMoveCount`。即使是不含采用次数的 `.ybb`，也可以使用 `depth` / `random`。在不含深度的开局库中，由于所有着法的 depth 均为 0，`depth` 的选择方式与 `count` 相同。优先开局库与之前一样，仅使用最先找到该局面的文件，不会与低优先级文件中的着法进行比较或混合。explore 注册局面的选择也与以往一样优先处理。当 `BookSelectValue=false` 时，照常应用 `NarrowBook`，随后通过 `ConsiderBookMoveCount` 或等概率抽取进行选择。

合法性验证还会排除走出后会回到最近 16 手以内局面的着法。不过，若某步着法的分值不高于行棋方的千日手分值（`DrawValueBlack` / `DrawValueWhite`），即使重复局面也不会吃亏，因此予以保留。因己方连续将军而回到先前局面的着法，无论分值高低均予以排除；因对方连续将军而回到先前局面的着法，则予以保留。这是因为开局库在同一局面下可能会再次选择相同着法，局面回退后便会重复相同走法导致千日手，从而无法维持开局库的分值。被排除的着法会通过 `info string book move <着法> repeats a previous position ...` 输出提示；若没有剩余候选着法，则转入搜索。若存在被排除的着法，评估值差（`BookEvalDiff` 等）的基准取剩余着法中的最大值与千日手分值二者的较大值。explore 指定的着法同样适用该排除规则。

## 先后手各自的评估值差与 depth 下限

通过 `BookEvalBlackDiff` / `BookEvalWhiteDiff` / `BookDepthBlackLimit` / `BookDepthWhiteLimit`，可以为先手方和后手方分别设置不同的 `BookEvalDiff` / `BookDepthLimit` 值。评估值差的基准与 count 无关，始终为候选着法中的最大 value。例如，轮到后手时有 (value 100, count 10) 和 (value 120, count 5) 这 2 步着法，若 `BookEvalWhiteDiff=0`，则仅保留 value 为 120 的着法。通用的 `BookEvalDiff` 同样以候选着法中的最大 value 为基准。

- 每次 probe 时都会检查 root 局面行棋方对应的单独设置：若大于等于 `0`，则采用该值；若为 `-1`，则采用当时的通用值（`BookEvalDiff` / `BookDepthLimit`）。评估值差与 depth 下限各自独立决定。
- 即使通过 `FlippedBook` 命中了先后手翻转局面，使用的仍然是原始 root 局面行棋方的设置值。
- 生效结果与 `setoption` 的发送顺序无关。后续修改通用值不会覆盖单独设置的值；对单独设置发送 `-1`，即可恢复为使用通用值的状态。超出范围或非数字的值会被忽略，并向标准错误输出警告（`info string Warning: ...`）。
- 筛选开局库着法时输出的 info string 中，会显示实际生效值对应的选项名（使用通用值时为 `BookEvalDiff`，使用单独设置时为 `BookEvalBlackDiff` 等）。

示例：若 `BookEvalDiff=30`、`BookEvalBlackDiff=10`、`BookEvalWhiteDiff=-1`，则评估值差为先手方 10、后手方 30。此时若设置 `BookEvalDiff=50`，则变为 10 / 50；若再设置 `BookEvalBlackDiff=-1`，则变为 50 / 50。

下面是一个配置示例：使用开局库直至第 200 手（含），先后手评估值差均为 0，depth 下限设为先手禁用、后手为 5（`BookFile` 请根据实际使用的开局库进行调整）。通过 `NarrowBook=false` 禁用按出现率排除，通过 `ConsiderBookMoveCount=false` 取消按 count 加权并改为等概率抽取（前提是 `BookSelectValue` 保持默认值 `false`）。通过 `IgnoreBookPly=true`（与默认值相同）忽略手数查询局面，并通过 `BookOnTheFly=true` 不全量读取，而是直接在文件中检索。

```text
setoption name BookFile value user_book1.db
setoption name BookMoves value 200
setoption name BookEvalBlackDiff value 0
setoption name BookEvalWhiteDiff value 0
setoption name BookDepthBlackLimit value 0
setoption name BookDepthWhiteLimit value 5
setoption name NarrowBook value false
setoption name ConsiderBookMoveCount value false
setoption name IgnoreBookPly value true
setoption name BookOnTheFly value true
```

## 不全量读取即可使用大型开局库 (BookOnTheFly)

默认情况下（`BookOnTheFly=false`），会在 `isready` 时将整个开局库文件读入内存。由于内存占用和 `isready` 耗时均与开局库大小成正比，对于超过数百万局面的开局库，请使用 `setoption name BookOnTheFly value true`。只要文件按规定顺序排列，除无着法局面（见下文）外，probe 的结果（候选着法、value、depth、采用次数，以及经过各项过滤和 `IgnoreBookPly`、`FlippedBook`、`BookExploreFile` 处理后的选择）与全量读取一致。`.ybb` 在 on-the-fly 模式下不检查排序，因此若文件未排序，会出现无法命中的局面。

- **文件排序**：`sfen` 行必须按 SFEN 字符串（字节）顺序排列，rshogi 开局库工具的输出即为此顺序。只要不同手数的同一局面彼此相邻，按包含手数排序或去除手数排序均可。执行 `isready` 时会对文件中的 1,024 处位置进行抽样以检查排序；若发现逆序，则输出 `info string Error opening book file ...: book file is not sorted by SFEN ...`，并在不使用开局库的情况下继续运行。由于采用抽样检查，局部乱序可能会被遗漏（此类局面将无法查到）。
- **占用资源**：仅持有打开的文件句柄，不构建索引。引擎的内存占用不会随开局库大小而增加。
- **`isready`**：仅打开文件并抽样检查排序，无论开局库多大都能很快完成。
- **probe**：在文件上通过二分查找查询局面。单次查找需要执行若干次小块读取（每次约 8 KiB，次数与文件大小成对数关系），并读取去除手数后相同的所有局面行（若存在不同手数的重复项，则全部读取）。若数据已在操作系统的文件缓存中，耗时不足 1 毫秒；否则取决于存储设备的随机读取速度。由于 ponder 补全和 `FlippedBook` 重新查询，1 次 probe 会执行数次查找。
- **读取错误**：probe 过程中发生读取错误或遇到非 UTF-8 行时，会将该局面视为无开局库，并输出 `info string Error reading book file: ...`。在为补全 ponder 而查询子局面时若发生错误，则不会输出任何信息，直接返回不带预计应手的 bestmove。而在全量读取模式下，遇到此类情况会在 `isready` 阶段直接读取失败。
- **无着法局面**：若命中不含着法行的 `sfen` 行，则视为无开局库，即使启用了 `FlippedBook` 也不会重新查询翻转局面。全量读取不会收录此类局面，因此会重新查询翻转局面；这是所选着法可能与全量读取不一致的唯一情况。
- 上述关于排序、抽样和读取量的说明针对文本 `.db` 文件。关于 `.ybb`，请参见[下文](#二进制开局库-ybb)。

### 替换开局库文件

当 `BookOnTheFly=true` 时，每次执行 `isready` 都会重新打开文件。只要在对局间隙放入新的开局库并发送 `isready`，从下一盘对局起就会查询新文件。

- 替换时，请先以其他文件名写入，再用 `mv` 替换（rename），或者直接使用新文件名并修改 `BookFile`。若直接就地覆盖当前已打开的文件，在下一次 `isready` 之前的 probe 可能会读到尚未写完的内容。
- 在 Windows 上，替换已打开的文件可能会失败。遇到此情况，请使用新文件名并修改 `BookFile`。

在全量读取模式（`BookOnTheFly=false`）下，若待读取文件的路径（含优先开局库解析后的路径）以及 `IgnoreBookPly` 设置均与上次相同，执行 `isready` 时不会重新读取。若替换了同一路径下的文件，请重启引擎或修改 `BookFile`。

### 验证与全量读取的一致性

可以通过以下测试，在实际开局库文件上验证所有局面（包括不同手数和先后手翻转局面）的查询结果和 probe 选择均与全量读取一致（无着法局面除外）。

```bash
RSHOGI_BOOK_EQUIV_PATH=/path/to/book.db cargo test --release -p rshogi-book -- --ignored
```

## 二进制开局库 (.ybb)

在 `BookFile` 中指定 `.ybb`（`YANE-BINBOOK-V1`）后，即可使用与文本 `.db` 相同的选项。文件格式通过文件开头的 magic 区分。如果 `BookFile` 指定了 `.db` 但该文件不存在，而将扩展名替换为 `.ybb` 后的文件存在，则会读取后者并输出 `info string book file fallback: <.db> -> <.ybb>`。

- **查询方式**：根据局面生成 YaneuraOu 格式的 PackedSfen，对按 PackedSfen 顺序排列的 index 进行二分查找。当 `IgnoreBookPly=false` 时，只有手数也一致才会命中（`.ybb` 对同一盘面只能保存一条记录，因此不存在仅手数不同的重复项）。启用 `FlippedBook` 时，会用先后手翻转后的局面重新查询，并将着法翻转。无法转换为 PackedSfen 的局面（例如缺少玉将的局面）无法查询。
- **不包含的信息**：不包含 ponder 和采用次数（count）；各着法的 depth 分为包含（flags 的 bit0）和不包含（视为 0）两种版本。ponder 通过查询子局面的首位着法来补全，`ConsiderBookMoveCount` 按等概率处理，`NarrowBook` 不执行任何操作。
- **与 `.db` 的 probe 结果一致的条件**：`.ybb` 由包含相同局面集合的 `.db` 转换而来，`.db` 不包含 ponder，同一局面内的 count 值均相同，`.ybb` 包含 depth（flags 的 bit0）或设置了 `BookDepthLimit=0`，且不使用依赖 count 的选项（`NarrowBook=false` 且 `ConsiderBookMoveCount=false`）。如果使用 count，`.db` 会依据 count 筛选着法并按权重抽取，而 `.ybb` 不做筛选且等概率抽取，因此选出的着法可能会不同。
- **无着法的局面**：若命中的局面包含 0 个着法，则视为无开局库记录，即使启用 `FlippedBook` 也不会重新查询翻转局面。若因手数不同而未命中，则会重新查询翻转局面。
- **全量加载（`BookOnTheFly=false`）**：将整个文件直接加载到内存中。内存占用与文件大小相同；更改 `BookFile` 等选项重新加载时，在新旧数据切换完成前会暂时占用 2 倍内存。对于较大的 `.ybb` 文件，建议启用 `BookOnTheFly=true`。`isready` 的耗时即为读取文件的时间。
- **`BookOnTheFly=true`**：仅读取 header（32 byte），index 和着法均直接从文件中查询。不会对排序进行抽样检查。index 必须按 PackedSfen 的字节顺序排列，否则会出现无法命中的局面。单次查询仅读取局面数对数次的 44 byte index，以及该局面的着法。
- **损坏的文件**：包含未知 flags 的文件、相对于局面数而言过短的文件，以及扩展名为 `.ybb` 但 magic 不符的文件，均会在打开时被拒绝（会先校验 header 再读取主体）。扩展名不是 `.ybb` 且 magic 也不符的文件会作为文本 `.db` 读取。着法区域被截断的局面会被视为 probe 读取错误。

可以使用从 `.db` 中等间隔抽取的局面，验证实际的 `.ybb` 与包含相同局面集合的 `.db`（按去除手数后的 SFEN 顺序排列）的查询结果和 probe 选择是否一致（若省略 `.db`，则仅查询无让子的初始局面）。

```bash
RSHOGI_YBB_PATH=/path/to/book.ybb RSHOGI_YBB_DB_PATH=/path/to/book.db \
  cargo test --release -p rshogi-book -- --ignored real_ybb
```

## 优先开局库

在查询 `BookFile` 之前，会先查询带编号的其他开局库文件。如果设置 `BookFile=user_book1.db`，则会按以下顺序查询同一目录下的这些文件。

```text
user_book1-000.db
user_book1-001.ybb
user_book1-002.db
...
user_book1.db
```

- **编号**：从 `000` 开始逐一递增查找，遇到第一个缺失的编号即停止（如果不存在 `000`，则不使用优先开局库）。不足 3 位的编号在前面补 0，`1000` 及以后保持原位数。
- **扩展名**：每个编号使用 `.db` 或 `.ybb` 均可。如果两者同时存在，则使用与 `BookFile` 扩展名相同的文件，并输出 `info string priority book file exists twice. use : <路径>`。如果 `BookFile` 不以 `.db` / `.ybb` 结尾，则不查找优先开局库。
- **查询方式**：从第一个文件起按顺序查询局面，仅当未收录该局面（包括着法数为 0 的局面）时，才继续查询下一个文件。若 `FlippedBook=true`，则会在每个文件中连同翻转局面一并查询后，再进入下一个文件。若在命中的文件中经 `BookEvalDiff` 等过滤后没有剩余候选着法，也不会再查询后续文件。为补全 ponder 而查询子局面时，也遵循相同顺序。对于没有着法行的 `sfen` 行，在 `BookOnTheFly=true` 的文本 `.db` 和 `.ybb` 中会视为“着法数为 0 的局面”并转到下一个文件，而在全量加载的文本 `.db` 中不会将其注册为局面，因此会继续查询翻转局面。
- **读取错误**：如果在 probe 过程中发生文件读取错误，则该局面视为无开局库记录，不再查询后续文件。这是因为无法确定读取失败的文件中是否收录了该局面，若改用优先级较低的文件中的着法，可能会违背用前面文件覆盖着法的意图。而加载时（`isready`）的失败可以通过报错行察觉，因此会跳过该文件，继续使用其余文件。
- **选项**：`BookOnTheFly`、`IgnoreBookPly`、`FlippedBook`、`BookEvalDiff` 等选项适用于所有文件。
- **`isready`**：按查询顺序对每个文件输出 `info string book loaded: ...`（全量加载）或 `info string book opened on the fly: ...`。无法读取的文件会输出错误信息并跳过，继续使用其余文件。增删优先开局库文件后，会在下一次 `isready` 时重新加载。

## 指定局面的开局库着法随机选择

通过 `setoption name BookExploreFile value book/explore.txt` 指定，并在 `isready` 时加载。设为空字符串或执行 `setoption name BookExploreFile value <empty>` 可恢复为禁用状态。相对路径以运行时的工作目录为基准（不使用 `BookDir`）。路径变更后会在下一次 `isready` 时重新加载。加载成功后若想重新加载同一路径，需先清空再重新指定。

```text
# 在无让子的初始局面中尝试两个开局库着法（手数栏可省略）
sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1 7g7f 2g2f
```

空行以及去除前导空白后以 `#` 开头的行会被忽略。每行格式为 `sfen <盘面> <行棋方> <持驹> [<手数>] <USI着法> [<USI着法> ...]`。局面键会对持驹顺序等进行归一化，并忽略手数。同一局面的多行记录以后出现的为准，同一行中的重复着法会合并为一个。对于格式无效的行，会输出带行号的 `info string` 警告并将其忽略；加载完成后会通知已注册的局面数量。若文件无法读取（包括无效 UTF-8），会发出警告并保持未加载状态，即使路径未变，也会在下一次 `isready` 时重试加载。

仅对满足 `USI_OwnBook`、`BookMoves` 及开局库命中条件的局面生效。若未直接匹配且 `FlippedBook=true`，也会查询翻转局面，并将指定的着法翻转后使用。在指定的着法中，将合法且存在于开局库中的着法按书写顺序作为候选着法，使用现有的 `BookRng` 等概率选取。该选择优先于评估值差、评估值下限、深度、`NarrowBook`、`BookSelectValue` 和 `ConsiderBookMoveCount`，ponder 则按常规方式根据选中的开局库着法解析。非法着法或开局库中不存在的着法会被排除，且在加载后对每组局面与着法仅警告一次。若没有剩余候选着法，则回退到常规选择；若局面不在列表中，或该项设置为空字符串，则保持原有行为。选中时会以 `info string book explore: 2g2f from [7g7f, 2g2f]` 的格式记录。
