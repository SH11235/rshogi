<!-- i18n-source: 0987eb79210d4043889fd9cf7ecfac1df6c15bd7 -->
[日本語](csa-client-records.md) | **English** | [简体中文](csa-client-records.zh-CN.md) | [繁體中文](csa-client-records.zh-TW.md)

# CSA Client Game Records, JSONL, and Output

Recording reference companion to the [Connection and Execution Guide](csa-client.en.md). Covers configuration, output formats, and recording after reconnection.

## `[record]` — Saving Game Records

```toml
[record]
enabled = true
dir = "./records"
filename_template = "{datetime}_{sente}_vs_{gote}"
save_csa = true   # CSA format
save_sfen = true  # SFEN position sequence (for generating training data)
save_jsonl = true # JSONL compatible with analyze_selfplay / kifu_player (one file per game in dir/jsonl/)
# jsonl_out = "./runs/csa-jsonl" # To change the JSONL output directory
live_jsonl = false # Append moves live to JSONL during a game (see below)
```

Template variables: `{datetime}`, `{game_id}`, `{sente}`, `{gote}`

For game IDs and player names used in filenames, Unicode letters, digits, `-`, and `_` are preserved, and all other characters are replaced with `_`. The original names and IDs are preserved inside the game records. `filename_template` is shared across CSA, SFEN, and JSONL, and inserts an identifier based on the full-precision game start time, process ID, and game ID before the trailing player pair. The default is `<datetime>_<id>_<sente name>_vs_<gote name>`. Even with a custom template, the actual player pair is appended at the end so that records where gote has not played a move can still be aggregated. The player pair is also appended to names that merely contain `_vs_` without ending in the actual gote name. Games are distinguished even when started in the same second with the same player names, or when using a template without a date/time. Reconnection preserves the start time, and both live JSONL and the final saved file use the same name. Existing completed files are never overwritten and are instead reported as save errors. SFEN files are created only for games that contain moves with evaluation scores.

`engine_cmd.label_black` / `label_white`, `move.engine`, and `result.winner` in JSONL all use the CSA player names following the same rules. Characters such as `.` and `@` are preserved, and only filenames are sanitized to safe characters. An empty name becomes `unknown`; if both players have the same label, ` (black)` and ` (white)` are appended respectively to distinguish them within the game. Because labels for same-name games include the sente/gote side, check the actual meta labels when aggregating multiple games.

Distinct names consisting of standard alphanumeric characters, `-`, and `_` are kept as-is. `source: "csa_client"` in meta distinguishes single-game logs from game-pair logs. Past JSONL files are not rewritten. Because older logs may have `_`-replaced names in meta while keeping the original name in winner, match against the original CSA name and the winning/losing side when aggregating old and new labels containing special characters. Original names cannot be uniquely recovered from labels that collided after character replacement.

`analyze_selfplay` aggregates single-game CSA files on a per-game basis. Older logs without `source` are identified by the CSA client marker string in the existing `engine_cmd.note`; an explicit `source` takes precedence if present. If the replaced sente and gote labels collide in an old log, aggregation is rejected. Because CSA games are not independent pairs with swapped sides, `--sprt` is rejected regardless of whether `--allow-partial` is specified. Because `floodgate_record` normalizes names when matching against older logs, names differing only in special characters may map to the same aggregation key. Take care if you need to distinguish them by the original labels inside the JSONL files.

Setting `live_jsonl = true` appends each finalized move one by one to the JSONL file (at the same path as `save_jsonl`) during the game. Opening it with `kifu_player --tournament-dir <dir>/jsonl --live` lets you **spectate your engine's ongoing game in real time, move by move with evaluation scores** (low latency since it does not go through wdoor). While moves are being appended, the file has no result line, and readers treat it as an ongoing game (result unknown). When the game ends, it is replaced with the complete contents as usual (including the result line). Append failures only emit a warning and the game continues. This has no effect if `save_jsonl = false`.

### Aggregating JSONL

JSONL is for local analysis and is not sent to the server. It is saved by default to preserve millisecond elapsed times, `nodes`, `nps`, and `seldepth`, which cannot be recovered from CSA's `T<sec>`. You can change the output directory with `--jsonl-out DIR` or `record.jsonl_out`. Set `record.save_jsonl = false` to disable only JSONL, or `record.enabled = false` to disable all recording.

```bash
cargo run -p tools --release --bin analyze_selfplay -- records/jsonl/*.jsonl
cargo run -p tools --release --bin analyze_selfplay -- --json records/jsonl/*.jsonl
```

Each game is written to one JSONL file, and multiple games are aggregated together using the glob above. The schema uses the same three record types as selfplay: `meta`, `move`, and `result`. `meta.game_id` stores the game ID. `move.eval` contains `score_cp`, `score_mate`, `depth`, `seldepth`, `nodes`, `time_ms`, `nps`, and `pv`. `eval` is unavailable on the opponent's turn, and the timing information in `engine_timing` covers only your own engine's values. Options reloaded from the configuration file between games are recorded in the meta of games that start after the reload takes effect. Earlier games and past JSONL files are not rewritten.

Because the opponent's binary path and USI options cannot be obtained from CSA, the opponent's entry in `path_black` / `path_white` is set to `remote:<player_name>`. The `label_*` and `winner` fields used for aggregation follow the label rules described above.

### Continuing Game Records Across Reconnection

When recovering from a mid-game disconnection using `Reconnect_Token`, `csa_client` replays the moves accumulated in memory before the disconnection from the game's starting position, and verifies them against the current position (board, pieces in hand, and side to move) in the re-sent `Game_Summary` as well as `Current_Turn` in `Reconnect_State`. If they match, it carries over the start time along with the existing moves and search information, saving `.csa`, `.sfen`, and `.jsonl` as a single continuous file for the entire game even across reconnections. The `{datetime}` in the filename also stays set to the original game start time.

If the position, game ID, players, or your side do not match, a `[REC] resume 局面不一致` warning is emitted and only the portion from the resume position onward is saved as a fragment. In this case, `_reconnect_fragment` is appended to the filename for all formats, and a `RECONNECT_FRAGMENT` comment along with the mismatch reason is also recorded in the CSA file. `kifu_publish` excludes fragments using this trailing marker. Because `floodgate_record` does not automatically exclude fragments, collect only complete continuous records into a separate input directory when aggregating overall game results.

## Output

### Logs

```
[2026-03-28T12:00:00.123Z INFO] CSA対局クライアント起動
[2026-03-28T12:00:00.456Z INFO] [CSA] ログイン成功: rshogi_v1
[2026-03-28T12:00:30.789Z INFO] [CSA] 対局開始: START:game123
[2026-03-28T12:10:15.012Z INFO] 対局 #1 結果: Win | 通算: 1勝 0敗 0分
```

`--log-level debug` displays CSA communication and outgoing USI commands, while `trace` also displays incoming USI lines including search info.

### Game Record Files

Saved per game in the `records/` directory:

- `20260328_120030_<id>_rshogi_v1_vs_opponent.csa` — CSA format (with evaluation score comments)
- `20260328_120030_<id>_rshogi_v1_vs_opponent.sfen` — SFEN position sequence (tab-separated: SFEN, move, evaluation score)

The CSA format follows the same line order as wdoor (Floodgate) public game records: a move line → a `T<sec>` line → a `'** <sente-view eval> <pv>` line (the comment applies to the immediately preceding move), followed at the end by the game-end lines (the end-of-game command, `'summary:<reason>:<sente name> <win|lose|draw>:<gote name> <win|lose|draw>`, and `'$END_TIME:YYYY/MM/DD HH:MM:SS`). Evaluation scores and principal variations are recorded only for our own engine's moves; opponent moves have no `'**` line (the opponent's evaluation score is not sent during the game). To publish game records containing evaluation scores for both players, import the wdoor version using `wdoor` in [kifu_publish](../crates/tools/docs/kifu_publish.md).

- `$START_TIME` / `'$END_TIME:` are written in JST regardless of the host machine's time zone (CSA timestamps have no time zone designator, and game record servers interpret them as JST). The `{datetime}` in filenames and `timestamp` in JSONL remain in local time.
- Main time is written as `$TIME_LIMIT:HH:MM+SS` (hours:minutes of main time + seconds of byoyomi), and Fischer increment is written in a `'Increment:<sec>` comment, matching wdoor. Any fractional minute under 1 minute in main time is truncated.
- For the evaluation score, only the last primary info line (`multipv` omitted or `multipv 1`) that contains both score and PV on the same line is used. If a subsequent primary line has only a score or only a PV, it is not adopted. Values such as depth, nodes, and time are also taken solely from the adopted line. It is verified that the first move of the PV matches the played move and that every move in the PV is legal from the position immediately before the move was played. If a PV is also completely legal from the position immediately before the opponent's previous move, no evaluation score is attached because it cannot be determined which position the principal variation belongs to. This extra check is skipped at the start of a game before the opponent has made a move. When the previous position is unknown (such as after a reconnection without move history), no evaluation score is attached to a PV starting with a drop. Any token that cannot be parsed as a move (such as `win`, `resign`, or `rep_draw`) and everything following it is truncated, and the remaining one or more moves are checked. If a token parses as a move but is illegal mid-line, it is not truncated and the entire evaluation is omitted. Engines that do not output a principal variation, or that return a move different from the last primary principal variation, will not receive an evaluation score. The same conditions apply to evaluation scores in CSA game records and JSONL as well as search info in move events. Intermediate `SearchInfo` events retain the last observed value of each field.
- The game outcome is stored in the `'summary:` line, which is always written for games with a decided result.

Older versions of `csa_client` wrote the evaluation score as `'* <eval> <pv>` **before** the move and omitted `'summary:` and `'$END_TIME:`. Readers such as `kifu_player` support both formats.

#### Recording End-of-Game Reasons

The reason line sent by the server before the final result (`#WIN` / `#LOSE` / `#DRAW` / `#CENSORED` / `#CHUDAN`) is recorded in `result.reason` in JSONL and in the end-of-game lines in CSA.

| Server reason line | JSONL `reason` | CSA end-of-game command | `'summary:` reason |
|---|---|---|---|
| `#RESIGN` | `resign` | `%TORYO` | `toryo` |
| `#TIME_UP` | `time_up` | `%TIME_UP` | `time up` |
| `#ILLEGAL_MOVE` | `illegal_move` | None | `illegal move` |
| `#JISHOGI` + `#WIN` / `#LOSE` (successful entering king declaration) | `win_declaration` | `%KACHI` | `kachi` |
| `#JISHOGI` + `#DRAW` | `jishogi` | `%JISHOGI` | `jishogi` |
| `#OUTE_SENNICHITE` | `oute_sennichite` | None | `oute_sennichite` |
| `#SENNICHITE` | `sennichite` | `%SENNICHITE` | `sennichite` |
| `#MAX_MOVES` | `max_moves` | `%MAX_MOVES` | `max_moves` |
| `#ABNORMAL` (e.g., opponent disconnection) | `abnormal` | `%CHUDAN` | `abnormal` |
| Unknown reason line + `#WIN` / `#LOSE` | `abnormal` | `%CHUDAN` | `abnormal` |
| `#CHUDAN` | `interrupted` | `%CHUDAN` | (not written) |
| `#WIN` / `#LOSE` with no reason line | `win` / `lose` | `%TORYO` | `toryo` |
| `#DRAW` with no reason line | `sennichite` | `%SENNICHITE` | `sennichite` |

- For a loss by illegal move and perpetual check, no `%` command is written and the record ends with `'summary:`, matching actual wdoor records.
- If the game ends before the echo of our own move is returned (an illegal move by our side, or a move received after loss on time), that move was not accepted by the server and is therefore excluded from the moves in CSA / SFEN / JSONL. On a loss by illegal move, it is recorded in CSA as a `'ILLEGAL_MOVE(<move>)` comment.
- If the connection drops after we send `%TORYO` / `%KACHI` without receiving the server's result, JSONL records the sent command (`resign` / `win_declaration`), but because the outcome is undecided, CSA ends with `%CHUDAN` only (neither `%TORYO` / `%KACHI` nor `'summary:` is written). All undecided games are handled the same way regardless of reason.
- For games where the connection to the server is lost mid-game, no end-of-game reason is recorded, and the CSA file ends at the last move.
- The `'summary:` reason strings match the 9 variants observed in actual wdoor game records (~24,000 games from June–July 2026): `toryo` / `time up` / `sennichite` / `kachi` / `abnormal` / `illegal move` / `oute_sennichite` / `max_moves` / `oute_kaihimore`. Since `oute_kaihimore` (leaving the king in check) arrives as `#ILLEGAL_MOVE` at the protocol level and cannot be distinguished, it is written as `illegal move`. `jishogi` is a custom label not present in wdoor.

For the built-in CSA server as well, consistency between move notifications for millisecond and minute clocks and `Time_Unit` is verified by integration tests using a real `GameRoom` and TCP connections. Each player's remaining time matches the server's time deduction, and the time spent recorded in saved CSA V2 game records remains in seconds.

Because stop requests are also checked while receiving the summary body, Ctrl-C or stopping the sink exits the wait even against a server that sends an incomplete body.

Undecided results in JSONL have `outcome: "interrupted"` (suspended) / `"censored"` (terminated) and omit `winner`. `reason` preserves the received reason, falling back to the outcome if empty. The legacy format `draw` + `reason: "interrupted"` / `"censored"` can still be identified as undecided, whereas draws and terminated games cannot be distinguished from logs that retain only `draw` / `max_moves`.

### When Saving Fails

Existing files with different contents, or completed JSONL files for the same game, are left untouched. When resuming or finalizing a live JSONL file, the client verifies the game ID, start time, incomplete status, and consistency with existing contents. An existing `.jsonl.tmp` file with the same name is also not overwritten. Verify that no other save process is running, move the leftover temporary file aside, and check the saved game record.

### Per-Side Total Main Time

`Time+` and `Time-` in `Game_Summary` are read separately for sente and gote, and each side's remaining time is passed to the engine's `go btime ... wtime ...` command. In JSONL, `meta.settings.btime` is sente's initial main time (ms), and `wtime`—added when clock settings such as total main time, byoyomi, or increment differ between sente and gote—is gote's initial main time (ms). `wtime` is also added when only byoyomi or increment differs, though it does not represent gote's byoyomi or increment. As before, `byoyomi` / `binc` use sente's values. If `wtime` is absent, both sides share the same settings. In CSA, `$TIME_LIMIT` represents sente's clock; when the clocks differ, both sides' values are recorded in milliseconds in `'Time+:Total_Time_Ms:...,Byoyomi_Ms:...,Increment_Ms:...` and `'Time-:Total_Time_Ms:...,Byoyomi_Ms:...,Increment_Ms:...` comments. When both sides have the same settings, the recording format is unchanged.
