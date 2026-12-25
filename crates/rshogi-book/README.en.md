<!-- i18n-source: 028e88d52adabf012d15b37ba9a3667c2d32f2db -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi-book

`rshogi-book` is a crate that loads text opening books `.db` (`YANEURAOU-DB2016`) and binary opening books `.ybb` (`YANE-BINBOOK-V1`) and probes a single book move at the root position. In the USI integration, the Book-related options of `rshogi-usi` are reflected in `BookOptions`.

## Opening Book Probe Options

| USI Option | Default | Description |
| --- | --- | --- |
| `USI_OwnBook` | `true` | Master switch for using the opening book. If `false`, probing is disabled. |
| `BookFile` | `no_book` | Book file name (`.db` or `.ybb`). If `no_book` or empty, no opening book is loaded. If a `.db` file is specified and does not exist, a `.ybb` file with the same name is loaded instead if present. See [below](#binary-opening-book-ybb). If priority opening books such as `<name>-000.db` exist in the same directory, they are looked up first. See [below](#priority-opening-books). |
| `BookExploreFile` | `<empty>` (empty string; disabled) | UTF-8 file specifying positions whose book moves are selected with equal probability. |
| `BookDir` | `book` | Directory against which a relative `BookFile` path is resolved. |
| `BookMoves` | `16` | Use the opening book up to this move count. |
| `BookEvalDiff` | `30` | Keep only candidate moves whose value is within this difference from the maximum value among candidates. |
| `BookEvalBlackLimit` | `0` | Lower bound on value for adopting a move when sente is to move. |
| `BookEvalWhiteLimit` | `-140` | Lower bound on value for adopting a move when gote is to move. |
| `BookDepthLimit` | `0` | Lower bound on depth for the leading move. `0` disables this check. |
| `BookEvalBlackDiff` / `BookEvalWhiteDiff` | `-1` | `BookEvalDiff` when sente / gote is to move at the root position. If `-1`, `BookEvalDiff` is used. Range: `-1` to `99999`. See [below](#separate-evaluation-score-differences-and-depth-lower-bounds-for-sente-and-gote). |
| `BookDepthBlackLimit` / `BookDepthWhiteLimit` | `-1` | `BookDepthLimit` when sente / gote is to move at the root position. If `-1`, `BookDepthLimit` is used. `0` disables this check. Range: `-1` to `99999`. |
| `NarrowBook` | `false` | When count information is available, exclude moves with an appearance rate below 10%. |
| `BookSelectValue` | `false` | Select the move with the maximum value from the remaining candidates after evaluation score filtering. Ties are broken according to `BookValueTieBreak`. When `true`, takes precedence over `NarrowBook` / `ConsiderBookMoveCount` / uniform random selection. |
| `BookValueTieBreak` | `count` | Tie-breaking method when `BookSelectValue=true`. `count`: descending count → ascending USI order (as before). `depth`: descending depth → descending count → ascending USI order. `random`: choose uniformly at random among moves tied for the maximum value. |
| `ConsiderBookMoveCount` | `false` | If `true`, select moves randomly with probability proportional to count. If all counts are 0, choose uniformly at random. |
| `IgnoreBookPly` | `true` | Look up positions while ignoring the SFEN move count. By default, candidates from identical positions with different move counts are merged into a single lookup. Set to `false` for opening books that choose different moves depending on move count (matches only when the move count also matches; in tournaments with preset opening moves before game start or games starting from a mid-game position, move counts will shift and fail to match). |
| `FlippedBook` | `true` | On a miss, search again using the flipped position (180°-rotated with sides swapped). |
| `BookOnTheFly` | `false` | If `true`, look up positions from the file on each probe instead of loading the entire opening book into memory. Intended for large opening books. See [below](#using-large-opening-books-without-full-loading-bookonthefly). |

The selection order evaluates `BookSelectValue` after legality checks, `BookDepthLimit`, and `BookEvalDiff` / value lower-bound filtering. `BookValueTieBreak` applies only to moves tied for the maximum value among those that passed the evaluation score filter, and takes precedence over `NarrowBook` / `ConsiderBookMoveCount`. Even for `.ybb` files without selection counts, `depth` / `random` can still be used. In opening books without depth information, all moves have depth 0, so `depth` behaves identically to `count`. As before, priority opening books use only the first file in which the position is found and do not compare or merge moves with lower-priority files. Selection for positions registered in the explore file also continues to take precedence as before. When `BookSelectValue=false`, `NarrowBook` is applied as before, followed by `ConsiderBookMoveCount` or uniform random selection.

During legality checks, any move that returns to a position from within the last 16 plies is also excluded. However, moves whose value is less than or equal to the side to move's fourfold repetition value (`DrawValueBlack` / `DrawValueWhite`) are kept, since repeating causes no loss. Moves that return via your own perpetual check are excluded regardless of value, while moves that return via the opponent's perpetual check are kept. This is because an opening book may choose the same move in the same position, so returning to a prior position can repeat the same sequence into a fourfold repetition and fail to preserve the book's value. Excluded moves are reported via `info string book move <move> repeats a previous position ...`, and if no candidates remain, the engine falls back to search. If any moves were excluded, the reference value for the evaluation score difference (`BookEvalDiff`, etc.) is the greater of the maximum value among the remaining moves and the fourfold repetition value. Moves specified in the explore file are excluded in the same way.

## Separate Evaluation Score Differences and Depth Lower Bounds for Sente and Gote

With `BookEvalBlackDiff` / `BookEvalWhiteDiff` / `BookDepthBlackLimit` / `BookDepthWhiteLimit`, you can configure different `BookEvalDiff` / `BookDepthLimit` values for sente and gote. The reference for the evaluation score difference is the maximum value among the candidates regardless of count. For example, if gote is to move with two moves (value 100, count 10) and (value 120, count 5) and `BookEvalWhiteDiff=0`, only the move with value 120 is kept. The shared `BookEvalDiff` also uses the maximum value among the candidates as its reference.

- On each probe, the value for the side to move at the root position is checked: if it is `0` or greater, that value is used; if it is `-1`, the current shared value (`BookEvalDiff` / `BookDepthLimit`) is used. The evaluation score difference and depth lower bound are determined independently.
- Even when a flipped position (sides swapped) is matched via `FlippedBook`, the value used is still that of the side to move in the original root position.
- The result does not depend on the order of `setoption` commands. Changing the shared value later preserves the side-specific values, and sending `-1` for a side-specific value reverts it to using the shared value. Out-of-range or non-numeric values are ignored, and a warning (`info string Warning: ...`) is written to standard output.
- The info string emitted when filtering book moves includes the option name of the value used (`BookEvalDiff` if shared, `BookEvalBlackDiff`, etc. if side-specific).

Example: With `BookEvalDiff=30`, `BookEvalBlackDiff=10`, and `BookEvalWhiteDiff=-1`, the evaluation score difference is 10 for sente and 30 for gote. Setting `BookEvalDiff=50` changes this to 10 / 50, and then setting `BookEvalBlackDiff=-1` changes it to 50 / 50.

Below is a configuration example that uses the opening book up to move 200, sets the evaluation score difference to 0 for both sente and gote, disables the depth lower bound for sente, and sets it to 5 for gote (adjust `BookFile` to the opening book you are using). `NarrowBook=false` disables exclusion by appearance rate, and `ConsiderBookMoveCount=false` selects moves uniformly at random without weighting by count (assuming `BookSelectValue` is left at its default `false`). `IgnoreBookPly=true` (same as the default) ignores move count during lookup, and `BookOnTheFly=true` searches directly on disk without loading the entire file into memory.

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

## Using Large Opening Books Without Full Loading (BookOnTheFly)

By default (`BookOnTheFly=false`), the entire book file is loaded into memory on `isready`. Because memory usage and `isready` time grow proportionally with the size of the opening book, use `setoption name BookOnTheFly value true` for opening books with more than several million positions. Provided the file is sorted in the required order, the probe results (candidate moves, value, depth, selection count, and the final selection after applying all filters, `IgnoreBookPly`, `FlippedBook`, and `BookExploreFile`) are identical to full loading, except for positions with no moves (see below). On-the-fly mode for `.ybb` does not verify sort order, so unsorted files will cause some positions not to match.

- **File ordering**: `sfen` lines must be sorted in SFEN string (byte) order. Output from rshogi's opening book tools follows this order. As long as identical positions with different move counts are adjacent, sorting either with or without the move count is acceptable. On `isready`, 1,024 locations in the file are sampled to check the sort order; if an out-of-order pair is found, `info string Error opening book file ...: book file is not sorted by SFEN ...` is emitted and execution continues without an opening book. Because this is sampling-based, localized ordering errors may be missed (those positions will not be found).
- **In-memory state**: Only an open file handle is kept, with no index built. Engine memory usage does not increase with the size of the opening book.
- **`isready`**: It only opens the file and verifies ordering via sampling, so it completes quickly regardless of opening book size.
- **probe**: Looks up positions using binary search on the file. Each lookup performs a number of small reads proportional to the logarithm of the file size (around 8 KiB per read), plus reading the lines for matching positions ignoring move count (including all duplicates with different move counts, if any). When resident in the OS file cache, this takes less than a millisecond; otherwise, speed is determined by the storage device's random read performance. Completing a ponder move or re-searching via `FlippedBook` causes a single probe to perform several lookups.
- **Read errors**: If a read error or non-UTF-8 line occurs during a probe, that position is treated as a book miss and `info string Error reading book file: ...` is emitted. Errors encountered while looking up a child position to fill in the ponder move emit nothing and return bestmove without a predicted reply. With full loading, loading itself fails on `isready` in such cases.
- **Positions without moves**: When an `sfen` line with no move lines is encountered, it is treated as a book miss and `FlippedBook` does not re-search the flipped position. Because full loading does not register such a position, it does re-search the flipped position; this is the only case where the selected move can differ from full loading.
- The above descriptions of ordering, sampling, and read volume apply to text `.db` files. For `.ybb`, see [below](#binary-opening-book-ybb).

### Replacing Book Files

With `BookOnTheFly=true`, the file is reopened on every `isready`. If you place a new opening book between games and send `isready`, lookups from the next game onward will use the new file.

- To replace a file, write it under a different name and replace it with `mv` (rename), or use a different filename and update `BookFile`. Overwriting an open file in place may cause probes before the next `isready` to read partially written contents.
- On Windows, replacing an open file may fail. In that case, use a different filename and update `BookFile`.

With full loading (`BookOnTheFly=false`), if the resolved file paths to read (including priority opening books) and `IgnoreBookPly` are unchanged from the previous load, `isready` will not reload the book. When replacing a file at the same path, either restart the engine or change `BookFile`.

### Verifying Equivalence with Full Loading

You can verify with the following test that, on an actual book file, the lookup results and probe selections for all positions (including different move counts and flipped positions with sides swapped) match full loading (excluding positions without moves).

```bash
RSHOGI_BOOK_EQUIV_PATH=/path/to/book.db cargo test --release -p rshogi-book -- --ignored
```

## Binary opening book (.ybb)

Specifying a `.ybb` (`YANE-BINBOOK-V1`) file for `BookFile` lets you use it with the same options as a text `.db` file. The format is identified by the magic at the beginning of the file. If `BookFile` specifies a `.db` file that does not exist, and a file at the same path with only the extension changed to `.ybb` exists, that file is loaded and `info string book file fallback: <.db> -> <.ybb>` is output.

- **Lookup**: Generates a YaneuraOu-format PackedSfen from the position and performs a binary search on the index sorted in PackedSfen order. When `IgnoreBookPly=false`, a lookup hits only if the move count also matches (a `.ybb` file can hold only one entry for the same board position, so there are no duplicates with different move counts). `FlippedBook` retries the lookup with the flipped position (180°-rotated with sente and gote swapped) and flips the resulting moves. Positions that cannot be converted to PackedSfen, such as positions missing a king, cannot be looked up.
- **Omitted information**: Does not store ponder moves or selection counts (count). Per-move depth is stored in some versions (bit0 of flags) and omitted in others (treated as 0). Ponder moves are filled in with the top move looked up from the child position, `ConsiderBookMoveCount` selects with equal probability, and `NarrowBook` does nothing.
- **Conditions for probe results to match `.db`**: The `.ybb` file is converted from a `.db` file with the same set of positions, the `.db` file has no ponder moves, count values are uniform within each position, the `.ybb` file stores depth (bit0 of flags) or `BookDepthLimit=0`, and options that use count are not used (`NarrowBook=false` and `ConsiderBookMoveCount=false`). When count is used, `.db` narrows moves by count and performs weighted random selection, whereas `.ybb` does not narrow moves and selects with equal probability, so the chosen move may differ.
- **Positions with no moves**: If a matched position has 0 moves, it is treated as having no opening book entry, and even with `FlippedBook` enabled it does not retry with the flipped position. If it missed because the move count did not match, it does retry.
- **Full load (`BookOnTheFly=false`)**: Reads the entire file into memory as is. Memory usage equals the file size, and temporarily doubles when reloading after changing `BookFile` or similar options until the new data replaces the old. For large `.ybb` files, `BookOnTheFly=true` is recommended. The time spent in `isready` is the time required to read the file.
- **`BookOnTheFly=true`**: Reads only the header (32 bytes), and looks up both the index and moves directly from the file. No spot-checking of the sort order is performed. The index must be sorted in PackedSfen byte order; if it is not, some positions will fail to match. Each lookup reads only 44 bytes of the index a logarithmic number of times in the number of positions, plus the moves for that position.
- **Corrupted files**: Files with unknown flags, files that are too short for the number of positions, and files with a `.ybb` extension whose magic does not match are rejected upon opening (the header is verified before reading the body). Files without a `.ybb` extension whose magic does not match are read as text `.db` files. A position whose move section is truncated is treated as a read error during probe.

You can verify that lookup results and probe selections match between an actual `.ybb` file and a `.db` file with the same set of positions (sorted by SFEN excluding the move count) using positions sampled at regular intervals from `.db` (omitting `.db` only looks up the standard starting position).

```bash
RSHOGI_YBB_PATH=/path/to/book.ybb RSHOGI_YBB_DB_PATH=/path/to/book.db \
  cargo test --release -p rshogi-book -- --ignored real_ybb
```

## Priority opening books

Additional numbered book files are looked up before `BookFile`.
For `BookFile=user_book1.db`, the following files in the same directory are looked up in this order:

```text
user_book1-000.db
user_book1-001.ybb
user_book1-002.db
...
user_book1.db
```

- **Numbering**: Searches starting from `000`, incrementing by 1, and stops at the first missing number (if `000` does not exist, no priority opening books are used). Numbers with fewer than 3 digits are zero-padded; from `1000` onward, the digits are used as is.
- **Extensions**: Either `.db` or `.ybb` may be used for each number. If both exist, the one with the same extension as `BookFile` is used, and `info string priority book file exists twice. use : <path>` is output. If `BookFile` does not end with `.db` or `.ybb`, priority opening books are not searched.
- **Lookup**: Looks up the position starting from the first file in order, proceeding to the next file only when the position is not present (including positions with 0 moves). When `FlippedBook=true`, each file is searched up to its flipped position before moving on to the next file. Even if filters such as `BookEvalDiff` leave no candidate moves in the matched file, subsequent files are not looked up. The same order is used when looking up a child position to fill in a ponder move. An `sfen` line with no move lines is treated as a "position with 0 moves" in `BookOnTheFly=true` text `.db` and `.ybb` files and advances to the next file, whereas in a full-load text `.db` file it is not registered as a position, so the flipped position is looked up.
- **Read errors**: If a file read error occurs during a probe, the position is treated as having no opening book entry, and subsequent files are not looked up. Because it is unknown whether the unreadable file contained that position, choosing a move from a lower-priority file could go against the intent of overriding moves in an earlier file. Failures during loading (`isready`) are visible from the error lines, so that file is skipped and loading continues with the remaining files.
- **Options**: Options such as `BookOnTheFly`, `IgnoreBookPly`, `FlippedBook`, and `BookEvalDiff` are shared across all files.
- **`isready`**: Outputs either `info string book loaded: ...` (full load) or `info string book opened on the fly: ...` for each file in lookup order. Unreadable files emit an error and are skipped, continuing with the remaining files. Adding or removing priority opening books triggers a reload on the next `isready`.

## Random selection of book moves for specified positions

Specify the file with `setoption name BookExploreFile value book/explore.txt` and load it with `isready`.
You can disable it again by setting an empty string or `setoption name BookExploreFile value <empty>`.
Relative paths are resolved against the current working directory at runtime (`BookDir` is not used). If the path changes, it is reloaded on the next `isready`. To reload the same path after a successful load, clear it to empty once and specify it again.

```text
# Try two book moves from the standard starting position (the move count field is optional)
sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1 7g7f 2g2f
```

Blank lines and lines whose first non-whitespace character is `#` are ignored. Each line has the format `sfen <board> <side-to-move> <hand> [<move-number>] <USI-move> [<USI-move> ...]`.
Position keys normalize details such as the order of pieces in hand and ignore the move count. If multiple lines specify the same position, the later line wins; duplicate moves on the same line are deduplicated.
Invalid lines emit an `info string` warning with the line number and are ignored, and the number of registered positions is reported after loading.
If the file cannot be read (including invalid UTF-8), a warning is emitted, it remains unloaded, and loading is retried on the next `isready` even if the path has not changed.

Only positions that satisfy `USI_OwnBook`, `BookMoves`, and opening book hit conditions are targeted.
If there is no direct match and `FlippedBook=true`, the flipped position is also searched, and the specified moves are flipped before use.
Among the specified moves, those that are legal and present in the opening book are collected as candidates in the order listed, and one is chosen with equal probability using the existing `BookRng`.
This selection takes precedence over evaluation score difference, minimum evaluation score, depth, `NarrowBook`, `BookSelectValue`, and `ConsiderBookMoveCount`, while ponder is resolved from the selected book move as usual.
Illegal moves and moves not present in the opening book are excluded, with a warning emitted once per (position, move) pair after loading.
If no candidates remain, selection falls back to normal behavior; positions not in the list or an empty setting preserve the existing behavior.
When a move is selected, it is logged in the format `info string book explore: 2g2f from [7g7f, 2g2f]`.
