<!-- i18n-source: f709b371890943d3f59870af7764203b041a892d -->
[日本語](README.md) | **English** | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# Example floodgate Operations Scripts

Example scripts that turn routine operations around wdoor floodgate (spectating, aggregating results, browsing your own records, and rebuilding) into single commands. All scripts use `$HOME`-relative paths and can be overridden via environment variables, so they work without modification under the standard layout (repo at `~/development/rshogi`, operations directory at `~/floodgate/`). Copy them to your preferred location (e.g., `~/floodgate/`) to use.

| Script | Purpose | Prerequisites |
|---|---|---|
| `watch.sh` / `watch.ps1` | **Live-spectate any game on wdoor** (including games between other players) | Pre-built binaries only. No config file, authentication, or operations dir needed |
| `tui.sh` | Browse your engine's game records in a TUI (with live follow) | csa_client operations layout (see below) |
| `stats.sh` | Aggregate your engine's results + display wdoor rating | Same as above |
| `rebuild_tools.sh` | Batch rebuild all 4 related binaries (guarded while csa_client is running) | repo clone |

## Just Want to Spectate First (No Config File Required)

```bash
# Run from the repo root (can be placed anywhere)
cp docs/examples/floodgate/watch.sh ~/floodgate/
~/floodgate/watch.sh                 # All games for the current day
~/floodgate/watch.sh Sora_Ginko      # Only games by specified AI(s) (partial match on player name; comma-separated for multiple)
```

In the background, `floodgate_pipeline live-mirror` ([details](../../../crates/tools/docs/floodgate_pipeline.md)) continuously mirrors the day's game records from wdoor, while the `kifu_player` ([details](../../../crates/tools/docs/kifu_player.md)) TUI opens in the foreground. Select an ongoing game in the TUI and press `f` for live follow (continuously displays the latest move). Closing the TUI (`q`) automatically stops the mirror as well. Mirrored game records remain in `~/floodgate-mirror/<target>/` so you can review them later.

On Windows, use `watch.ps1` (**PowerShell 7 = pwsh required**; Windows PowerShell 5.1 is unsupported because it garbles Japanese comments in UTF-8 without BOM; Windows Terminal recommended). The behavior is the same, and specifying multiple players also works the same way with `.\watch.ps1 name,name`.

## csa_client Operations Layout (Prerequisite for stats.sh / tui.sh)

Recommended layout when running your own engine on floodgate. Because the config file contains credentials (trip), place it outside the repo ([example config file](../csa-client-floodgate.en.toml.example); see [csa-client.md](../../csa-client.en.md) for each field):

```
~/floodgate/
├── active.toml          # csa_client config file (making this a symlink to a per-model config file makes switching easy)
├── records/             # [record].dir. CSA/SFEN game records + ratings_cache.tsv
│   └── jsonl/           # per-game JSONL ([record].save_jsonl; read by tui.sh)
└── logs/
```

If you set `export CSA_CLIENT_CONFIG=~/floodgate/active.toml` in `.bashrc` or similar, `stats.sh` (= `floodgate_record`) automatically derives the aggregation directory, your player name, and the rating cache path from the config file.

## Publishing Game Records After Games Finish

After a game finishes, use `kifu_publish wdoor` ([details](../../../crates/tools/docs/kifu_publish.md)) to import the Floodgate games in records into the rshogi game record server. The server fetches each game record from wdoor once and saves it, so both players' evaluation scores and principal variations are included. Already-saved games are skipped without doing anything, so you can run this repeatedly on the same records either manually or on a schedule.

```bash
export RSHOGI_API_BASE=https://<host>/api/v1
export RSHOGI_ADMIN_TOKEN=...   # Admin token. Do not hardcode in config files or scripts
kifu_publish wdoor --records-dir ~/floodgate/records
```

For older games whose game records are no longer on wdoor, specify an archive of wdoor-format CSA files with `--archive-dir` to upload the game body from there. If any game fails, the exit code is 1.

## Overriding with Environment Variables

If you are not using the standard layout, override the paths via environment variables for each script:

| Variable | Default | Used by |
|---|---|---|
| `RSHOGI_REPO` | `~/development/rshogi` | watch / tui / stats / rebuild_tools |
| `KIFU_PLAYER` | `$RSHOGI_REPO/target/release/kifu_player` | watch / tui |
| `FLOODGATE_PIPELINE` | Same, `floodgate_pipeline` | watch |
| `FLOODGATE_RECORD` | Same, `floodgate_record` | stats |
| `FLOODGATE_WATCH_DIR` | `~/floodgate-mirror` | watch |
| `FLOODGATE_RATINGS` | `~/floodgate/records/ratings_cache.tsv` | watch |
| `FLOODGATE_RECORDS` | `~/floodgate/records` | tui |
| `CSA_CLIENT_CONFIG` | `~/floodgate/active.toml` (filled in by stats.sh) | stats |

The shell scripts assume bash (Linux / WSL / macOS; empty array expansion is guarded so it works even on bash 3.2). However, `rebuild_tools.sh`'s detection of a running csa_client relies on GNU pgrep's `-a` (full command line output), so it does not work on macOS (BSD pgrep). If you run floodgate persistently on macOS, manually confirm it is stopped before building.

## Cautions

- **Do not run heavy builds on a machine where csa_client is running** (it competes with the playing engine for CPU and affects main time). `rebuild_tools.sh` detects a running instance and asks for confirmation.
- Binaries built on a machine with a newer glibc cannot be copied to a machine with an older glibc. Build them on each machine.
