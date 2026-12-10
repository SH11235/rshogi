<!-- i18n-source: f709b371890943d3f59870af7764203b041a892d -->
[日本語](README.md) | [English](README.en.md) | [简体中文](README.zh-CN.md) | **繁體中文**

# floodgate 維運腳本範例

這些範例腳本可將 wdoor floodgate 周邊的日常維運（觀戰、戰績統計、瀏覽自己的紀錄、重新建置）
簡化為單一指令。所有腳本皆採用相對於 `$HOME` 的路徑，並支援以環境變數覆寫；
若為標準配置（repo 位於 `~/development/rshogi`、維運目錄位於 `~/floodgate/`），
不需修改即可執行。請複製到任意位置（例如：`~/floodgate/`）使用。

| 腳本 | 用途 | 前提條件 |
|---|---|---|
| `watch.sh` / `watch.ps1` | **即時觀戰 wdoor 上的任意對局**（亦可觀戰他人之間的對局） | 僅需已建置的二進位檔。完全不需要設定檔、驗證或維運目錄 |
| `tui.sh` | 以 TUI 瀏覽自家引擎的對局紀錄（即時追蹤） | csa_client 維運目錄配置（見下文） |
| `stats.sh` | 統計自家引擎的戰績，並並列顯示 wdoor 等級分 | 同上 |
| `rebuild_tools.sh` | 批次重新建置相關的 4 個二進位檔（csa_client 運作中時具備防護機制） | repo clone |

## 若只想先觀戰（不需設定檔）

```bash
# 在 repo root 執行（存放位置不拘）
cp docs/examples/floodgate/watch.sh ~/floodgate/
~/floodgate/watch.sh                 # 當天的所有對局
~/floodgate/watch.sh Sora_Ginko      # 僅限指定 AI 的對局（對局者名稱採部分比對，多個名稱以 , 分隔）
```

背景會由 `floodgate_pipeline live-mirror`（[詳細說明](../../../crates/tools/docs/floodgate_pipeline.md)）
持續從 wdoor 鏡像同步當天的棋譜，前景則開啟 `kifu_player`
（[詳細說明](../../../crates/tools/docs/kifu_player.md)）的 TUI。在 TUI 中選擇進行中的對局
並按下 `f`，即可即時追蹤（持續顯示最新棋步）。關閉 TUI（`q`）時，鏡像同步也會
自動停止。鏡像同步下來的棋譜會保留在 `~/floodgate-mirror/<目標>/`，方便日後回看。

Windows 環境請使用 `watch.ps1`（**必須使用 PowerShell 7 = pwsh**。Windows PowerShell 5.1 會
導致無 BOM 的 UTF-8 日文註解產生亂碼，因此不支援。建議搭配 Windows Terminal）。操作方式
相同，指定多個對象時同樣使用 `.\watch.ps1 名稱,名稱` 即可。

## csa_client 維運目錄配置（stats.sh / tui.sh 的前提條件）

讓自家引擎參加 floodgate 時的建議目錄配置。由於設定檔包含驗證資訊
（識別字串（trip）），因此請放置於 repo 之外（[設定範例](../csa-client-floodgate.zh-TW.toml.example)，
各項說明請參閱 [csa-client.md](../../csa-client.zh-TW.md)）：

```
~/floodgate/
├── active.toml          # csa_client 設定檔（設為指向各模型設定檔的 symlink，方便切換）
├── records/             # [record].dir。CSA/SFEN 棋譜 + ratings_cache.tsv
│   └── jsonl/           # per-game JSONL（[record].save_jsonl，由 tui.sh 讀取）
└── logs/
```

只要先在 `.bashrc` 等檔案中設定 `export CSA_CLIENT_CONFIG=~/floodgate/active.toml`，
`stats.sh`（= `floodgate_record`）便會從設定檔自動推導出統計目錄、自身名稱與等級分快取路徑。

## 對局結束後公開棋譜

對局結束後，使用 `kifu_publish wdoor`（[詳細說明](../../../crates/tools/docs/kifu_publish.md)），
將 records 中的 Floodgate 對局匯入 rshogi 的棋譜伺服器。由於伺服器針對每場對局僅會
從 wdoor 擷取並儲存一次棋譜，因此會包含雙方對局者的評估值與主要變例。已儲存的對局會直接
跳過不處理，因此無論手動或排程定期執行，都可以對同一個 records 重複執行。

```bash
export RSHOGI_API_BASE=https://<host>/api/v1
export RSHOGI_ADMIN_TOKEN=...   # 管理權杖。請勿直接寫死在設定檔或腳本中
kifu_publish wdoor --records-dir ~/floodgate/records
```

對於 wdoor 上已不再保留棋譜的舊對局，只要以 `--archive-dir` 指定 wdoor 版 CSA 的封存目錄，
便會從該目錄上傳棋譜內容。若有失敗的對局，結束代碼會是 1。

## 以環境變數覆寫

若非標準配置，可透過各腳本的環境變數進行覆寫：

| 變數 | 預設值 | 使用的腳本 |
|---|---|---|
| `RSHOGI_REPO` | `~/development/rshogi` | watch / tui / stats / rebuild_tools |
| `KIFU_PLAYER` | `$RSHOGI_REPO/target/release/kifu_player` | watch / tui |
| `FLOODGATE_PIPELINE` | 同目錄下的 `floodgate_pipeline` | watch |
| `FLOODGATE_RECORD` | 同目錄下的 `floodgate_record` | stats |
| `FLOODGATE_WATCH_DIR` | `~/floodgate-mirror` | watch |
| `FLOODGATE_RATINGS` | `~/floodgate/records/ratings_cache.tsv` | watch |
| `FLOODGATE_RECORDS` | `~/floodgate/records` | tui |
| `CSA_CLIENT_CONFIG` | `~/floodgate/active.toml`（由 stats.sh 補上） | stats |

Shell 腳本以 bash 為執行前提（Linux / WSL / macOS；空陣列展開已做好防護，在 bash 3.2 下也能
正常運作）。不過 `rebuild_tools.sh` 偵測 csa_client 運作狀態的機制依賴 GNU pgrep 的
`-a`（輸出完整命令列），因此在 macOS（BSD pgrep）上無效。在 macOS 上讓
floodgate 常駐運作時，請務必先手動確認已停止後再進行建置。

## 注意事項

- **請勿在 csa_client 運作中的機器上執行高負載的建置**（會與對局引擎爭奪 CPU，影響基本時間）。
  `rebuild_tools.sh` 會偵測運作狀態並提示確認。
- 在 glibc 版本較新的機器上建置的二進位檔，無法直接複製到版本較舊的機器上使用，請在各台機器上分別建置。
