<!-- i18n-source: f709b371890943d3f59870af7764203b041a892d -->
[日本語](README.md) | [English](README.en.md) | **简体中文** | [繁體中文](README.zh-TW.md)

# floodgate 运维脚本示例

这些脚本示例将 wdoor floodgate 相关的日常运维（观战、战绩统计、查看自己的对局记录、重新构建）简化为单条命令。所有脚本均基于 `$HOME` 相对路径编写，并支持通过环境变量覆盖；若采用标准目录布局（repo 位于 `~/development/rshogi`、运维目录位于 `~/floodgate/`），无需修改即可直接运行。可复制到任意目录（例如 `~/floodgate/`）使用。

| 脚本 | 用途 | 前提条件 |
|---|---|---|
| `watch.sh` / `watch.ps1` | **实时观战 wdoor 上的任意对局**（也支持观看他人之间的对局） | 仅需已构建的二进制文件；完全不需要配置文件、认证或运维目录 |
| `tui.sh` | 在 TUI 中查看自有引擎的对局记录（实时跟踪） | csa_client 运维目录布局（见下文） |
| `stats.sh` | 统计自有引擎战绩，同时显示 wdoor 等级分 | 同上 |
| `rebuild_tools.sh` | 批量重新构建相关的 4 个二进制文件（csa_client 运行时有保护机制） | 已克隆的 repo |

## 只想先观战（无需配置文件）

```bash
# 在 repo 根目录执行（放置位置任意）
cp docs/examples/floodgate/watch.sh ~/floodgate/
~/floodgate/watch.sh                 # 当天的全部对局
~/floodgate/watch.sh Sora_Ginko      # 仅限指定 AI 的对局（按对局者名称部分匹配，多个名称用 , 分隔）
```

后台由 `floodgate_pipeline live-mirror`（[详情](../../../crates/tools/docs/floodgate_pipeline.md)）持续从 wdoor 镜像当天的棋谱，前台则打开 `kifu_player`（[详情](../../../crates/tools/docs/kifu_player.md)）的 TUI。在 TUI 中选中进行中的对局并按 `f` 即可实时跟踪（持续显示最新着法）。关闭 TUI（按 `q`）时，镜像也会自动停止。镜像下来的棋谱会保留在 `~/floodgate-mirror/<目标>/` 中，方便事后回看。

Windows 环境请使用 `watch.ps1`（**必须使用 PowerShell 7 = pwsh**。Windows PowerShell 5.1 会导致无 BOM 的 UTF-8 日语注释出现乱码，因此不支持。推荐使用 Windows Terminal）。行为完全一致，指定多个对象时同样使用 `.\watch.ps1 名称,名称` 即可。

## csa_client 运维目录布局（stats.sh / tui.sh 的前提）

以下是让自有引擎参加 floodgate 时的推荐目录布局。由于配置文件包含用于认证的识别字符串（trip），应放在 repo 之外（[配置示例](../csa-client-floodgate.zh-CN.toml.example)，各配置项说明请参考 [csa-client.md](../../csa-client.zh-CN.md)）：

```
~/floodgate/
├── active.toml          # csa_client 配置文件（设为指向各模型配置文件的 symlink 会更便于切换）
├── records/             # [record].dir。CSA/SFEN 棋谱 + ratings_cache.tsv
│   └── jsonl/           # per-game JSONL（[record].save_jsonl，供 tui.sh 读取）
└── logs/
```

在 `.bashrc` 等文件中设置 `export CSA_CLIENT_CONFIG=~/floodgate/active.toml` 后，`stats.sh`（即 `floodgate_record`）就会自动从配置文件推导出统计目录、己方名称和等级分缓存的路径。

## 终局后公开棋谱

对局结束后，使用 `kifu_publish wdoor`（[详情](../../../crates/tools/docs/kifu_publish.md)）将 records 中的 Floodgate 对局导入 rshogi 的棋谱服务器。服务器会从 wdoor 获取每盘对局的棋谱并保存（每局仅获取一次），因此其中包含双方对局者的评估值和主要变例。已保存的对局会直接跳过而不做处理，因此无论是手动执行还是通过定时任务，都可以对同一个 records 目录反复运行。

```bash
export RSHOGI_API_BASE=https://<host>/api/v1
export RSHOGI_ADMIN_TOKEN=...   # 管理员令牌。不要直接写入配置文件或脚本
kifu_publish wdoor --records-dir ~/floodgate/records
```

对于 wdoor 上已不再保留棋谱的旧对局，可通过 `--archive-dir` 指定 wdoor 版 CSA 归档目录，从中上传棋谱正文。若有任意一局失败，退出码将为 1。

## 通过环境变量覆盖

若未使用标准目录布局，可通过各脚本对应的环境变量进行覆盖：

| 变量 | 默认值 | 适用脚本 |
|---|---|---|
| `RSHOGI_REPO` | `~/development/rshogi` | watch / tui / stats / rebuild_tools |
| `KIFU_PLAYER` | `$RSHOGI_REPO/target/release/kifu_player` | watch / tui |
| `FLOODGATE_PIPELINE` | 同目录下的 `floodgate_pipeline` | watch |
| `FLOODGATE_RECORD` | 同目录下的 `floodgate_record` | stats |
| `FLOODGATE_WATCH_DIR` | `~/floodgate-mirror` | watch |
| `FLOODGATE_RATINGS` | `~/floodgate/records/ratings_cache.tsv` | watch |
| `FLOODGATE_RECORDS` | `~/floodgate/records` | tui |
| `CSA_CLIENT_CONFIG` | `~/floodgate/active.toml`（由 stats.sh 补全） | stats |

Shell 脚本要求使用 bash 运行（支持 Linux / WSL / macOS，已对空数组展开做了保护，在 bash 3.2 下也能正常运行）。不过，`rebuild_tools.sh` 中检测 csa_client 是否正在运行的功能依赖于 GNU pgrep 的 `-a` 选项（输出完整命令行），因此在 macOS（BSD pgrep）上无法生效。如果在 macOS 上常驻运行 floodgate，请在构建前手动确认其已停止。

## 注意事项

- **不要在运行 csa_client 的机器上执行高负载构建**（会与对局引擎争抢 CPU，影响基本用时）。`rebuild_tools.sh` 会检测运行状态并要求确认。
- 在 glibc 版本较新的机器上构建出的二进制文件，无法复制到 glibc 版本较旧的机器上运行，请在各台机器上分别构建。
