# rshogi-csa-server-workers デプロイ運用 Runbook

Cloudflare Workers 上で `rshogi-csa-server-workers` を運用するための
セットアップと運用手順をまとめる。**初回構築時** は §1〜§3 を順に実行する。
**通常運用** で参照するのは §4〜§6。

本 worker は **staging / production の 2 環境** を Cloudflare 上に分けて運用する:
- **staging**: `main` への push で自動 deploy される canary。runtime regression を
  early に検出する場として使う。
- **production**: 意図的な `workflow_dispatch` でのみ deploy される本番。shogi
  engine 側の改修だけが merge されたときに本番反映が走らないように切り分けている。

## 私的対局の運用設定

私的対局は `PRIVATE_CHALLENGE_ENABLED` で制御し、未指定・不正値は無効になる。
production の既定設定は無効のまま運用する。有効な環境での接続手順と失敗時の
再試行は [プロトコル参照](protocol-reference.md#921-workers-の私的対局) を参照。
`CHALLENGE_TTL_SEC` は秒単位で既定 3600、未消費招待数の上限は
`LOBBY_QUEUE_SIZE_LIMIT` と共通（既定 100）。招待用の時計名を `CLOCK_PRESETS` に登録する。

本人確認が必要な運用では両者の `WORKERS_HANDLE_AUTH` を設定する。
未登録 handle の自己申告を招待 token だけで防ぐことはできない。
私的対局の参加制限と棋譜・観戦の公開制御は別設定である。
GameRoom の準備・有効化・取消は Lobby からの内部呼出し専用で、外部 HTTP API として公開しない。

## 0. アーキテクチャ概要

staging / production の 2 環境はそれぞれ同じ shape を持つ Worker / DO / R2
構成を独立 namespace で運用する。下図は **1 環境分** のデータフロー:

```
┌──────────────────────────────────────────────────────────────────┐
│ Cloudflare edge — staging / production がそれぞれ同じ shape を持つ │
│                                                                  │
│  ┌──────────────────┐  WS upgrade  ┌─────────────────────────┐  │
│  │ Worker (router)  │ ───────────► │ Durable Object          │  │
│  │ src/router.rs    │              │ (GameRoom, 1 room = 1) │  │
│  │ - Origin check   │              │ src/game_room.rs        │  │
│  │ - id_from_name() │              │ - WS Hibernation        │  │
│  └──────────────────┘              │ - SQLite Storage        │  │
│                                    │ - Alarm API (時間切れ)  │  │
│                                    └────────┬────────────────┘  │
│                                             │ 終局時 PUT          │
│                                             ▼                    │
│                                    ┌────────────────────────┐    │
│                                    │ R2: KIFU_BUCKET        │    │
│                                    │   (CSA V2 棋譜)        │    │
│                                    │ R2: FLOODGATE_HISTORY  │    │
│                                    │   (1 対局 = 1 JSON)    │    │
│                                    └────────────────────────┘    │
└──────────────────────────────────────────────────────────────────┘
```

両環境の差分（同じ shape の各構成要素が、環境ごとに独立した namespace を持つ）:

| 区分 | staging | production |
|---|---|---|
| Worker name | `rshogi-csa-server-workers-staging` | `rshogi-csa-server-workers` |
| `KIFU_BUCKET` | `rshogi-csa-kifu-staging` | `rshogi-csa-kifu-prod` |
| `FLOODGATE_HISTORY_BUCKET` | `rshogi-csa-floodgate-history-staging` | `rshogi-csa-floodgate-history-prod` |
| GameRoom DO storage | 上記 Worker 配下で隔離（互いの SQLite に触れない） | 同左 |
| 起動経路 | `main` への push で自動 deploy | `workflow_dispatch (target=production)` |
| 設定ファイル | `wrangler.staging.toml` | `wrangler.production.toml` |

共通の振る舞い:

- 1 ルーム = 1 Durable Object instance（`id_from_name(room_id)` で決定論解決）
- WebSocket Hibernation を使い、対局アイドル中は worker を停止状態で保持
- 棋譜は R2 (`KIFU_BUCKET`)、Floodgate 履歴は R2 (`FLOODGATE_HISTORY_BUCKET`)
  にそれぞれ書き出す
- Alarm API で時間切れを検知して終局確定

## 1. 必要なもの

| 区分 | 要件 |
|---|---|
| Cloudflare アカウント | **Workers Free プランで本構成は動作**（詳細は §1.1）。本格運用で Free 制限を超える見込みなら Workers Paid を検討 |
| GitHub リポジトリ権限 | Settings → Environments / Secrets and variables への書き込み（Admin 相当） |
| ローカル環境 | [Vite+](https://viteplus.dev/) (Node.js + pnpm を `vp` で一括管理。pnpm version は `package.json` の `packageManager` で pin) / Rust toolchain (`rust-toolchain.toml` で pin) + `wasm32-unknown-unknown` target |

`wrangler` は `crates/rshogi-csa-server-workers/package.json` の devDependency
として `pnpm-lock.yaml` で version を pin 済み。global install ではなくリポジトリ
ローカルに install する経路に統一しているので、`vp install` だけでローカルと
CI のバージョンが一致する。

```bash
# Rust 側 (rust-toolchain.toml で channel pin 済み)
rustup target add wasm32-unknown-unknown
cargo install -q worker-build@^0.8 --locked

# Node 側 (Vite+ が Node + pnpm を一括管理、global install 不要)
curl -fsSL https://vite.plus | bash    # 初回のみ。Vite+ をインストール
cd crates/rshogi-csa-server-workers
vp install                              # `packageManager` の pnpm 経由で deps を install
```

以降 `wrangler` は `vp exec wrangler ...` または scripts (`vp run deploy:staging`
/ `vp run deploy:prod` 等) 経由で呼び出す。`npm install -g wrangler` /
`pnpm add -g wrangler` などの global install は不要。

> 💡 **Vite+ を使わない場合**: `cd crates/rshogi-csa-server-workers && pnpm
> install` で deps を入れた後、`pnpm exec wrangler <command>` または
> `pnpm run deploy:staging` 等で同じ scripts を叩ける。本 runbook は
> `vp` 経由のコマンドを基本形として記述するが、**`vp run X` ↔ `pnpm run X`
> / `vp exec wrangler X` ↔ `pnpm exec wrangler X` の置換が常に成立する**
> （`vp` は内部で `package.json` の `packageManager` の pnpm を呼んでいる
> だけ）。

### 1.1 プラン確認（Free でも動作する）

本構成は Workers Free プランで動作する:

- **SQLite-backed Durable Objects** は Free プランで利用可
  （`[[migrations]] new_sqlite_classes = ["GameRoom"]` 経路）
- **R2** は Free 枠で棋譜出力・Floodgate 履歴の通常運用に十分

ただし以下の Free 制限を恒常的に超える見込みなら Workers Paid (約 $5/月) を
検討する:

| 区分 | Workers Free 上限 |
|---|---|
| Workers requests | 100,000 / 日 |
| Workers CPU time | 10 ms / リクエスト（wall clock 上限は 30 秒。DO の WS は accept_web_socket → Hibernation でリクエスト単位に分解されるので、通常運用では制約にならない） |
| Durable Objects (SQLite-backed) ストレージ | 5 GB / アカウント (進行中対局 / grace registry / challenge registry を全部含む) |
| R2 ストレージ | 10 GB / 月 |
| R2 Class A ops（書込系: PUT / COPY / POST / LIST） | 1M / 月 |
| R2 Class B ops（読込系: GET / HEAD） | 10M / 月 |

> ℹ️ 上記値は 2026-05-09 に Cloudflare 公式ドキュメントで再確認した最新値。
> 2026-04 時点で本表に記載していた「R2 Class A 10M / Class B 1M」は
> [Issue #633](https://github.com/SH11235/rshogi/issues/633) で訂正:
> 公式の正しい値は **Class A 1M / Class B 10M** (書込系の方が ops 制限が厳しく、
> 読込系の方が 10 倍緩い)。Cloudflare 側の plan / limit は予告なく更新される
> ことがあるため、最新値は
> [Cloudflare Workers — Pricing](https://developers.cloudflare.com/workers/platform/pricing/)、
> [R2 — Pricing](https://developers.cloudflare.com/r2/pricing/)、および
> [Durable Objects — Limits](https://developers.cloudflare.com/durable-objects/platform/limits/)
> を参照すること。

### 1.1.1 Floodgate 想定 ops budget の見積もり

Floodgate 相当 (1 日 50 対局想定) の月次 ops 消費を 1 対局あたり概算で:

- **Class A ops/対局**: 対局開始時 live-games-index PUT + 終局時 CSA 本文
  PUT (date_key + by_id) + meta PUT + games-index PUT + Floodgate history
  PUT = **~6 ops/対局**。加えて cron sweep / backfill で同 prefix に
  数回 LIST が乗る (+5 ops 程度、月次合計に按分)。`DeleteObject` は
  Cloudflare R2 で Free operation のため Class A 集計外。
- **Class B ops/対局**: viewer 1 アクセスで list 1 + per-entry get 100 (#636
  の cache 60s で抑制効果込) = **~200 ops** (page size と viewer 数に依存)

50 対局/日 × 30 日 = 1,500 対局/月 の試算:

- Class A: 1,500 × 10 ≈ **15K ops/月** (Free 1M の 1.5%)
- Class B: 1,500 × 200 ≈ **300K ops/月** (Free 10M の 3%)
- DO storage: 終局後 cleanup (Issue #637) 前提で 100 MB 程度を上限想定

**Free 枠は十分余裕がある** が、PR #648 の cache が外れる / viewer scrape
botnet が来る等で Class B が 10x 増えると 30% 帯まで上昇する。alert 閾値
70% を [Issue #625](https://github.com/SH11235/rshogi/issues/625) で配信
連携することで監視を automate する。

[Workers & Pages → Plans](https://dash.cloudflare.com/?to=/:account/workers/plans)
で現プランを確認可能。CLI からは `vp exec wrangler login` を済ませた後で:

```bash
vp exec wrangler whoami
```

を打つと現在認証中のアカウント情報が出る。

## 2. 初回 Cloudflare / GitHub セットアップ

### 2.1 R2 buckets を作成

staging / production の両方に対して各 2 bucket（合計 4 bucket）を作る。

```bash
cd crates/rshogi-csa-server-workers

# staging
vp exec wrangler r2 bucket create rshogi-csa-kifu-staging
vp exec wrangler r2 bucket create rshogi-csa-floodgate-history-staging

# production
vp exec wrangler r2 bucket create rshogi-csa-kifu-prod
vp exec wrangler r2 bucket create rshogi-csa-floodgate-history-prod
```

bucket 名は `wrangler.staging.toml` / `wrangler.production.toml` の `bucket_name`
と一致させる。命名規約は Cloudflare 側の制約（小文字英数字 + ハイフン、
3〜63 文字、先頭末尾は英数字）に従う。

### 2.2 API token を作成

staging / production それぞれに対して別 token を発行する。

[Cloudflare Dashboard → My Profile → API Tokens](https://dash.cloudflare.com/profile/api-tokens)
から **Create Token** を 2 回繰り返す。

**推奨**: テンプレートから "Cloudflare Workers を編集する" (英語版: "Edit
Cloudflare Workers") を選択する。これだけで Workers Scripts / Workers KV /
Workers R2 / Workers Tail / membership read など実運用に十分な権限が一括
付与される。Account Resources は本リポジトリ用のアカウントのみに絞ること。

token 名は環境を識別できる文字列にする:

| token 名（例） | 用途 |
|---|---|
| `rshogi-csa-server-workers-staging-deploy` | `rshogi-csa-server-workers-staging` Environment の `CLOUDFLARE_API_TOKEN` に登録 |
| `rshogi-csa-server-workers-production-deploy` | `rshogi-csa-server-workers-production` Environment の `CLOUDFLARE_API_TOKEN` に登録 |

> ℹ️ Cloudflare API token のスコープは **アカウント単位**で、token を分けても
> 他環境の Worker を技術的に触れないという強制力はない。あくまで運用上の事故
> 防止 + rotation 容易化（片方が漏れた時に他方を巻き込まずに revoke できる）が
> 目的。

> ℹ️ Cloudflare 現行 API token モデルでは **Durable Objects は独立した
> permission category として存在しない**。DO migration 操作（`new_sqlite_classes`
> 等）は **`Workers スクリプト:編集`** 配下に内包されるため、preset に
> "Durable Objects" 行が無くても本構成の deploy は正常動作する。
>
> preset の権限内訳は Cloudflare 側仕様で更新されることがあるため、token 作成
> 直前のサマリ画面で **`Workers スクリプト:編集`**、**`Workers R2 Storage:編集`**、
> **`D1:編集`** が含まれていることを確認してから "Create Token" を押す。preset から
> どちらかが脱落していた場合は "Custom token" に切り替えて下表を反映する。

詳細を絞りたい場合は "Custom token" で以下を組み合わせる:

| Scope | Resource | Permission |
|---|---|---|
| Account | Workers Scripts | Edit （DO migration もここで covered）|
| Account | Workers R2 Storage | Edit |
| Account | D1 | Edit （deploy 前の `wrangler d1 migrations apply` で必要）|
| Account | Workers Tail | Read （`vp run tail:*` で必要）|
| Account | Account Settings | Read |
| User | Memberships | Read |

> ⚠️ 作成した token は **画面遷移すると 2 度と表示されない**。そのまま手元の
> パスワードマネージャ等に控えてから次へ進む。

### 2.3 Account ID を取得

[Cloudflare Dashboard](https://dash.cloudflare.com/) 右下の "Account details"
セクション → "Account ID" をコピー。staging / production で同じ値を使う。

### 2.4 GitHub Environments を構成

`rshogi-csa-server-workers-staging` / `rshogi-csa-server-workers-production` の
2 つの GitHub Environment を作成し、それぞれに **secret と variable の 2 種類**
を登録する設計にする:

- **secrets** (`CLOUDFLARE_API_TOKEN` / `CLOUDFLARE_ACCOUNT_ID`): 本セクション
  §2.4.1 / §2.4.2 で登録する
- **variables** (`WORKERS_HEALTH_URL`): §2.6 で初回 deploy 後に登録する

GitHub UI 上は各 Environment の編集画面で `Environment secrets` と
`Environment variables` の 2 タブが並んでいる（同じ画面内）。

Environment ベースにすることで、deploy job 側で
`environment: rshogi-csa-server-workers-staging` /
`environment: rshogi-csa-server-workers-production` を宣言した時に
**その環境に紐付いた secret / variable だけ** が注入される
（cross-env の取り違えが発生しない）。

> ℹ️ Environment 名に crate prefix (`rshogi-csa-server-workers-`) を付けるのは、
> 同 repository 内の他 crate（例: 将来 TCP server が独自 staging を持つ場合）
> と Environment 名が衝突しないようにするため。GitHub Environment は repository
> 単位の namespace なので、単に `staging` / `production` だと別 crate の deploy
> 経路と secret を共有してしまう恐れがある。

[Settings → Environments → New environment]:

#### 2.4.1 `rshogi-csa-server-workers-staging` environment

| 項目 | 値 |
|---|---|
| Name | `rshogi-csa-server-workers-staging` |
| Deployment branches | Selected branches → `main` のみ許可（`main` 以外の ref で `gh workflow run --ref <branch>` を打っても Deployment branches 制限により Environment 解決時に reject され、secret は注入されない gating になる） |
| Required reviewers | （任意。`main` への push で自動 deploy する設計なので unset を推奨） |

[Environment secrets] で:

| Secret | 値 |
|---|---|
| `CLOUDFLARE_API_TOKEN` | §2.2 で作成した staging 用 token |
| `CLOUDFLARE_ACCOUNT_ID` | §2.3 の Account ID |

#### 2.4.2 `rshogi-csa-server-workers-production` environment

| 項目 | 値 |
|---|---|
| Name | `rshogi-csa-server-workers-production` |
| Deployment branches | Selected branches → `main` のみ許可（同上の gating。`main` 以外の ref で dispatch を打てる構成は production secret 漏洩リスクが高い） |
| Required reviewers | **1 名以上の reviewer 設定を推奨**。`workflow_dispatch` を起動できるのは repository write 権限者なので、reviewer を立てておくと dispatch 1 アクションでの誤 deploy を防げる<br>本 Environment を参照する job は `deploy-production` 1 本に統合済（preflight credentials check / wrangler deploy / smoke check を同 job 内 step として直列実行）。Required reviewers を有効にしても **1 dispatch につき 1 回の承認** で全 step が走る |

[Environment secrets] で:

| Secret | 値 |
|---|---|
| `CLOUDFLARE_API_TOKEN` | §2.2 で作成した production 用 token |
| `CLOUDFLARE_ACCOUNT_ID` | §2.3 の Account ID |

> ℹ️ Repository secret に同名の値が既にある場合、Environment secret が優先
> される。Environment へ移管した後は repository secret を削除して二重管理を
> 解消することを推奨。

#### 2.4.3 移管中の中間状態の挙動

repository secret から Environment secret への移管中は以下のいずれかの状態に
なる。**どの段階で workflow が走っても deploy が壊れない fail-safe 設計**:

| 状態 | 挙動 |
|---|---|
| Environment が **未作成** | GitHub Actions は `environment: rshogi-csa-server-workers-<env>` を宣言した job 起動時に、対象 environment が存在しなければ **default 設定（Deployment branches 制限なし、Required reviewers なし、Environment secret 未登録）で auto-create する**。secret は何も注入されないので credentials check step が `can_deploy=false` を出して後続 deploy step を skip する。**ただし auto-create された Environment は protection rules が抜けた状態で残るため、§2.4.1 / §2.4.2 の手順で `main` only / Required reviewers を後付け設定する必要がある**（事前に手動作成しておくのが望ましい） |
| Environment **作成済み** + Environment secret **未登録** + repo secret 残存 | `environment:` 宣言した job では Environment secret が同名 repo secret を上書きする仕様。Environment secret が空なので `secrets.*` も空となり、credentials check step が `can_deploy=false` を出して後続 deploy step を skip する safe fallback が効く。**deploy が壊れることはない**（job は warning と共に成功扱いで終わる） |
| Environment secret **登録済み** | 通常運用。Environment secret が `secrets.*` に注入され、deploy が走る |

つまり **credentials check step が必ず fail-safe gate になる** ため、secret 値の登録
忘れや Environment 未作成で本番が落ちるシナリオは無い。ただし auto-create
された Environment は protection rules が抜けるので、`main` only と
Required reviewers の **作成時設定** 自体は §2.4.1 / §2.4.2 の通り重要。

### 2.5 Cloudflare 上で Worker secret を設定する

`wrangler.<env>.toml` の `[vars]` には書かない値を Cloudflare 側で secret
として登録する。本リポジトリで現状必要な secret:

| Secret | 用途 |
|---|---|
| `ADMIN_API_TOKEN` | WS 内 admin command (`%%ADMIN <token>`, [#621](https://github.com/SH11235/rshogi/issues/621)) や将来の HTTP admin endpoint の認可基盤として `crate::admin_auth` から参照する static API token (Floodgate audit [#560](https://github.com/SH11235/rshogi/issues/560))。生成 / rotation / admin client フロー / 旧 `ADMIN_HANDLE` 移行手順は [`docs/csa-server/admin_auth.md`](admin_auth.md) を参照。 |
| `PLAYER_ID_SECRET` | LOGIN の handle + password から公開用 opaque player ID を HMAC-SHA256 で導出する鍵。32 bytes 以上かつ前後空白なしの旧単一 string、または下記 versioned keyring JSON string を設定する。値をログ・R2・D1・APIへ出さない。未設定・不正時は対局を継続し handle 由来 legacy ID にフォールバックするが、credential 単位の集約が失われるため release 前に secret-sync の validation を通す。 |

`ADMIN_API_TOKEN` の設定 / rotation / admin client フローは
[`docs/csa-server/admin_auth.md`](admin_auth.md) に集約してある (token 生成、
secret 登録、rotation、削除、確認、`%%ADMIN` 受信時の応答仕様までカバー)。

`PLAYER_ID_SECRET` の新規環境では versioned keyring を推奨する（実値は例示しない）:

```json
{"active_version":"v1","keys":{"v1":"<32 bytes 以上のランダム値>"}}
```

`keys` は1〜8件に制限する。全keyは32 bytes以上で、versionは
`[a-z0-9]{1,16}` とする。

rotation は旧 key を残して `active_version` と新 key を追加する。例えば v1 から
v2 へ移すときは `keys` に v1/v2 の両方を置く。接続した選手について Worker が
旧 version ID（旧単一 string が作った `p_<digest>` を含む）を新 canonical ID の
alias として登録し、rating rebuild を要求する。alias 登録前に旧 key を削除すると
credential から旧 ID を導出できず、過去結果を統合できないため、対象選手の再接続と
§3.2.1 の rebuild 完了を確認するまでは旧 key を削除しない。

整合性 test (`tests/integration/wrangler_environment_toml_consistency.rs`) が
`wrangler.<env>.toml` の `[vars]` に `ADMIN_API_TOKEN` 等
[`ConfigKeys::LOCAL_DEV_ONLY_VARS_KEYS`](../../crates/rshogi-csa-server-workers/src/config.rs)
の値が混入していたら CI で fail させる契約。

> ℹ️ 旧 `ADMIN_HANDLE` (handle 自称 → admin 権限) は
> [#621](https://github.com/SH11235/rshogi/issues/621) で廃止された。
> Cloudflare 側に残った secret は
> `wrangler secret delete ADMIN_HANDLE --config wrangler.<env>.toml` で
> 除去できる ([`admin_auth.md`](admin_auth.md) §「旧 ADMIN_HANDLE からの移行」)。

### 2.6 (オプション) Health URL を Environment variable に設定

各 Environment の [Variables] tab で:

| Name | 値（例） |
|---|---|
| `WORKERS_HEALTH_URL` | staging: `https://stg.rshogi-csa-server.sh11235.com/health`<br>production: `https://rshogi-csa-server.sh11235.com/health` |

URL は各環境の wrangler toml が `routes` で宣言する Custom Domain
(`workers_dev = false` のため workers.dev 直 URL は公開されない)。
[Cloudflare Dashboard → Workers & Pages → 各 worker → Triggers → Routes] でも
確認できる。

これを設定すると、deploy 完了後に CI が `/health` を curl で叩いて 200 を確認する
smoke step が走る。値未設定でも smoke job は起動するが、step 内で
`::warning::WORKERS_HEALTH_URL not set on <Environment> Environment; skipping smoke check`
を出して `exit 0` で終わるため、CI 全体は成功扱いを維持したまま deploy 健全性
チェックだけ skip される。**§3 の初回 deploy が成功してから設定する** こと。

> ℹ️ 実装メモ: GitHub Actions の job-level `if:` は `environment:` 宣言の
> 解決 **前** に評価されるため、`if: ${{ vars.WORKERS_HEALTH_URL != '' }}`
> のような形では Environment variable が見えず常に false と評価される。
> このため smoke job は job レベルで gate せず、必ず起動して step 内 env で
> 解決した値を見て分岐する設計にしている。

## 3. 初回手動 deploy

CI 自動 deploy 前に、ローカルから 1 度手動で deploy して動作確認する。
**この手順は最初の 1 度だけ**。以降は CI が自動で deploy する（staging）か、
意図的な dispatch で deploy する（production）。

順序は **staging を先に立てて smoke check で OK を確認 → production を立てる**
にする。staging で発覚した不備が production に伝播しないようにする。

> ⚠️ `WS_ALLOWED_ORIGINS` はブラウザ経由（Origin ヘッダ付き）の WS Upgrade に対する
> CSRF 防御リストとして機能する。空のまま deploy すると **ブラウザからの Upgrade は
> 全 403** だが、Origin ヘッダを送らないネイティブ CSA クライアント
> （`rshogi-csa-client` など）は素通しで対局できる。web client 化が確定してから
> §3.5 の手順で Origin を追加すれば足りる。

### 3.1 staging を deploy する

`wrangler.staging.toml` の値を確認する（未設定なら通常の commit / merge 経路で更新する）:

- `[[r2_buckets]] bucket_name` が §2.1 で作成した staging bucket 名と一致しているか
- `[vars] WS_ALLOWED_ORIGINS` に staging client の Origin が入っているか
  （未確定なら空のままで OK。空のままでもネイティブ CSA クライアントは Origin 欠落で
  素通し。web client 化したときだけ Origin の追加が必要）
- 時計設定（`CLOCK_KIND` / `TOTAL_TIME_*` / `BYOYOMI_*`）を運用方針に合わせる
- `ENTERING_KING_RULE`（`%KACHI` 入玉ルール、USI トークン）を大会方針に合わせる。既定
  `CSARule27`（電竜戦・従来 WCSC・floodgate）。WCSC 2028 の 24点法インスタンスでは
  `CSARule24` を明示。未設定 / 不正値は `CSARule27` にフォールバック
- `ADMIN_API_TOKEN` と `PLAYER_ID_SECRET` を staging Cloudflare secret に登録済みか確認（§2.5 / [`admin_auth.md`](admin_auth.md)）。
  確認: `vp exec wrangler secret list --config wrangler.staging.toml`

```bash
cd crates/rshogi-csa-server-workers
vp exec wrangler login    # 初回のみ
vp run deploy:staging
```

`vp run deploy:staging` は `package.json` で
`wrangler deploy --config wrangler.staging.toml` のショートカット
（Vite+ 非使用時は `pnpm run deploy:staging` で同等。§1 末尾の置換ルール参照）。
`wrangler.staging.toml` の `[build] command = "worker-build --release"` が
`wrangler deploy` の前段で自動実行される。

成功すると Custom Domain `https://stg.rshogi-csa-server.sh11235.com/`
(wrangler.staging.toml の `routes` 宣言) にデプロイされる。

#### Smoke check

```bash
curl "https://stg.rshogi-csa-server.sh11235.com/health"
# → "rshogi-csa-server-workers v0.1.0"
```

WebSocket 疎通は別途 ws client で確認:

```bash
# `websocat` が無い場合は `cargo install websocat` か `brew install websocat` で入れる

# (a) ネイティブ CSA クライアント経路（Origin ヘッダなし）の確認:
websocat "wss://stg.rshogi-csa-server.sh11235.com/ws/test-room-1"
# 接続が確立すれば OK。Origin が無いリクエストは allowlist に関係なく素通しする。

# (b) ブラウザ経路（Origin 付き）の allowlist 確認:
websocat "wss://stg.rshogi-csa-server.sh11235.com/ws/test-room-1" \
  -H "Origin: https://csa-client-local"
# `wrangler.staging.toml` の `WS_ALLOWED_ORIGINS` に含まれている Origin を指定する。
# 含まれない値を渡すと `403 Forbidden Origin` で拒否される（allowlist の挙動確認）。
# 接続が確立すれば OK（"LOGIN ..." を入力すると Worker 側で受理する）。
```

成功したら §2.6 で `rshogi-csa-server-workers-staging` Environment の
`WORKERS_HEALTH_URL` を登録する。

### 3.2 production を deploy する

staging で動作確認できたら production も同様に立てる。

`wrangler.production.toml` の値を §3.1 と同様に確認する（bucket 名は §2.1 の
production bucket、`ADMIN_API_TOKEN` / `PLAYER_ID_SECRET` は production secret に登録済み）。

```bash
cd crates/rshogi-csa-server-workers
vp run deploy:prod    # Vite+ 非使用時は `pnpm run deploy:prod`（§1 末尾参照）
```

`https://rshogi-csa-server.sh11235.com/` にデプロイされる。
同様に smoke check し、`/health` URL を `rshogi-csa-server-workers-production`
Environment の variable に登録する。

### 3.2.1 player rating snapshot を warmup する

D1 migration 適用直後は `active_generation` が無いため、viewer の
`GET /api/v1/players*` は partial result を返さず `503 Ratings warming up` を返す。
deploy 後、環境ごとに既存の `ADMIN_API_TOKEN` を Authorization header にだけ載せ、
bounded warmup を実行する（token を query string や log に載せない）:

```bash
WORKER_URL="https://stg.rshogi-csa-server.sh11235.com"
curl --fail-with-body -X POST \
  -H "Authorization: Bearer ${ADMIN_API_TOKEN}" \
  "${WORKER_URL}/api/v1/admin/player-ratings/warmup"
```

レスポンスの `ready` が `true` になるまで同じ操作を繰り返す。1 回は最大180局を
処理し、現在の既存159局は最終の短い page を検出して同じ呼び出し内で公開できる。
cron も15分ごとに同じ bounded job を実行するが、release gate は cron 待ちにせず
この admin endpoint を使う。cron版は他のbackfill/sweepと発火時刻から25秒の
共有deadlineを使い、到達時はcursorを保持して次回へ継続する。admin版は独立HTTP
requestのため共有deadlineを持たず、レスポンスの `deadline_reached` は通常false。
初回公開後の key rotation / late insert rebuild 中は
旧 `active_generation` を返し続け、clean な次世代が完成した時点で切り替える。

### 3.2.2 外部棋譜を取り込む

wdoor の Floodgate 対局や大会棋譜は、管理トークン付きの API で取り込む。取り込んだ
対局は `source` が `wdoor` / `upload` になり、一覧・検索・単局 API にそのまま出る。
player ID を持たず、内部レーティングの集計とプレイヤー詳細の対局一覧には入らない
（取り込み後の warmup / 再集計は不要）。

```bash
# wdoor の対局 ID を渡すと、Worker が wdoor から CSA を 1 回だけ取得して保存する
curl --fail-with-body -X POST \
  -H "Authorization: Bearer ${ADMIN_API_TOKEN}" -H "Content-Type: application/json" \
  -d '{"wdoor_game_id":"wdoor+floodgate-300-10F+RAMU+Panda+20261009000001"}' \
  "${WORKER_URL}/api/v1/admin/games/import-wdoor"

# CSA 本文を直接送る（event は任意のタグ。source を "wdoor" にすると $EVENT の対局 ID から
# 参照取り込みと同じ game_id を決める）
jq -n --rawfile csa game.csa '{csa: $csa, event: "WCSC36"}' | curl --fail-with-body -X POST \
  -H "Authorization: Bearer ${ADMIN_API_TOKEN}" -H "Content-Type: application/json" \
  -d @- "${WORKER_URL}/api/v1/admin/games/upload"
```

- 応答は `{"game_id": "...", "created": true}`。保存済みの対局は本文を書き換えず
  `created: false` を返す（wdoor への再取得もしない）。`"force": true` を付けたときだけ
  上書きする。
- 本文は 512KB まで（超過は 413）。`$START_TIME` / `$END_TIME` は JST として解釈する。
- `upload` は `$START_TIME`（`YYYY/MM/DD HH:MM:SS` または `YYYY/MM/DD`）が必須で、無いと 422。
  `source: "wdoor"` のときは `event` の指定を無視し、`$EVENT` の対局 ID に含まれる
  ゲーム名（例 `floodgate-300-10F`）をタグにする。`$START_TIME` が無ければ対局 ID の時刻を使う。
- `upload` の持ち時間は `$TIME_LIMIT:HH:MM+SS`（持ち時間 + 秒読み）から読む。`'Increment:<秒>`
  が正の値ならフィッシャー（持ち時間 + 加算）として扱う。`$TIME_LIMIT` が無ければ持ち時間は
  記録しない。`source: "wdoor"` はゲーム名（`<名前>-<持ち時間秒>-<秒読み秒>`、末尾 `F` で
  フィッシャー）から読む。
- `import-wdoor` は対局中（`'summary:` 行なし）なら 409。wdoor に棋譜が無ければ 404 で、
  応答本文は固定文字列 `Not Found on wdoor`。手元アーカイブからの `upload` に切り替えて
  よいのはこの本文の 404 だけ（経路が無いなどの 404 は本文が異なる）。
- 指し手を初期局面から合法手として再生できない棋譜、`+` / `-` で始まる行が指し手の形に
  なっていない棋譜は 422。
- wdoor が 200 / 404 以外を返した、リダイレクトした、10 秒以内に応答しなかった、別の対局の
  本文を返した場合と、R2 / D1 への書き込みに失敗した場合は 502。
- **502 のあとは同じリクエストをそのまま再実行する。** 本文と meta まで書けていた対局は
  保存済みとして扱い、meta から一覧 index と検索用 D1 を書き直す（`created: false`）。
  検索用 D1 の cron backfill は全走査後は最新 100 件しか再訪しないので、過去日付の対局は
  この再実行でしか直らない。
- `force` の上書きが 502 で終わった場合は、`force` を付けたまま再実行する。途中で止まると
  本文と meta の版がずれたり、一覧から一時的に消えたりしうるが、`force` の再実行は本文・
  meta・一覧 index・D1 を必ず全部書き直す。
- 保存済みの meta が壊れて読めない対局は、`force` なしだと 502（本文
  `Stored meta is unreadable; retry with force`）になる。`force` を付けると、前回の終了時刻が
  分からないので `games-index/` 全体を R2 list で走査して（終局済み対局 1000 件につき list
  1 回、最大 30 回 = 3 万件）その対局の古い一覧 index を消してから書き直す。この経路に入ると
  `kifu_import_stale_index_scan_started` が、30 回で走査しきれなかった場合は
  `kifu_import_stale_index_scan_truncated` がログに出る（どちらも `level: "warn"`、`game_id` つき）。
- 既知の制限: `force` で終了時刻が変わる上書きと、cron の games-index backfill が同じ対局の
  古い meta を読んだ直後に重なると、古い一覧 index が書き戻されて同じ対局が一覧に 2 件出る
  ことがある。`force` をやり直しても消えない（meta は新しい終了時刻を持つので、古い index の
  key を計算できない）。上の走査が打ち切られた場合と合わせて、次の手順で手動で消す。
  1. `GET /api/v1/games/<game_id>` の `meta.ended_at_ms` を正しい終了時刻として控える。
  2. 一覧 API (`GET /api/v1/games`) を `next_cursor` でページ送りし、同じ `game_id` の entry が
     2 つ出る箇所を探す。`ended_at_ms` が 1 と違う方が古い index なので、その値を控える。
  3. 古い index の key は `games-index/<99999999999999 - 古い ended_at_ms を 14 桁ゼロ埋め>-<game_id>.json`。
     例: `ended_at_ms = 1791472810000` なら `games-index/98208527189999-<game_id>.json`。
  4. `wrangler r2 object delete <bucket>/<key> --remote` で消す（bucket は `wrangler.<env>.toml`
     の `KIFU_BUCKET` の `bucket_name`）。一覧 API の edge cache が切れる 60 秒後に 1 件に戻る。
- 上書きした対局の単局 API (`GET /api/v1/games/<id>`) は edge cache が切れる
  最大 600 秒後まで古い内容を返すことがある。
- **自前サーバー（この Worker）が出力した CSA の `upload` は非対応。** 自前サーバーの対局は
  最初から同じ一覧に入っている。形式も合わず、時刻が UTC で書かれている（9 時間ずれる）うえ、
  `%ILLEGAL_MOVE` の意味が CSA 規定と逆（手番側の負け）なので勝敗が反転する。

タグの一覧は `GET /api/v1/games/events` で取れる（他の一覧 API と同じ Origin 検査と 60 秒
キャッシュ）。件数は D1 の `event_tag_counts` テーブル（migration `0007_event_tag_counts.sql`）に
持ち、`games_search_index` の追加・変更・削除に合わせて trigger が更新する。`event` を持つ対局を `(event, source)` ごとに数え、件数の多い順に
`{"events": [{"event": "WCSC36", "source": "upload", "games": 123}]}` を返す。検索は
`GET /api/v1/games/search?source=wdoor,upload&event=WCSC36` のように `source` の複数指定と
`event` の完全一致で絞り込める（同じ URL の結果は 60 秒キャッシュ）。`total_count` は
条件に合う全件数、`has_next` は次のページがあるか。総件数は条件ごとに D1 の `search_totals`
テーブル（migration `0009_search_totals.sql`）に覚え、対局の追加・削除か、検索の条件に使う列の
変更があると trigger が空にする。このため、対局が変わらない間は同じ条件で数え直さない。`name` は対局者名の部分一致で、
D1 の `player_name_counts` テーブル（migration `0008_search_name_counts.sql`、名前ごとの局数を
trigger が更新する）から一致する名前を探し、その名前の対局を引く。

イベント（大会）の正式名称・主催・公式ページ・棋譜の配布元・利用条件の要約は、D1 の
`event_meta` テーブル（migration `0006_event_meta.sql`、主キーは `event`）に持つ。登録は
`PUT /api/v1/admin/events/{event}`（`{event}` は percent-encode した 1 階層。管理トークン必須）。

```bash
curl --fail-with-body -X PUT \
  -H "Authorization: Bearer ${ADMIN_API_TOKEN}" -H "Content-Type: application/json" \
  -d '{"title":"第36回世界コンピュータ将棋選手権","organizer":"...","official_url":"https://...","kifu_source_url":"https://...","terms_note":"..."}' \
  "${WORKER_URL}/api/v1/admin/events/WCSC36"
```

- `title` は必須（200 文字まで）。`organizer`（200 文字）、`official_url` / `kifu_source_url`
  （500 文字、`https://` か `http://` で始まる絶対 URL）、`terms_note`（1000 文字）は任意。
  制御文字（改行を含む）、長さ超過、それ以外の scheme の URL、ホストが空・壊れている URL
  （`https://:80`、`https://@`、`https://[broken` など）、ユーザー情報つきの URL
  （`https://user@example.org/`。公式リンクとして表示する値なので）は 400。本文に知らない項目があるときも
  400（全体の置き換えなので、項目名の綴り間違いで値が消えるのを防ぐ）。
- PUT は全体の置き換え。省略した任意項目は未登録（`null`）に戻る。対局が 1 つも無い `event` にも
  登録できる（棋譜の投入より先に入れてよい）。`event` は `upload` と同じ規則（前後の空白を除く、
  100 文字まで、制御文字なし）。
- 登録すると `GET /api/v1/games/events` の同じ `event` の要素（`source` 違いがあれば全部）に
  `"meta": {"title": ..., "organizer": ..., "official_url": ..., "kifu_source_url": ..., "terms_note": ...}`
  が付く（未登録の任意項目は `null`）。メタの無い `event` は `meta` キー自体が無い。一覧の件数と
  並び順は変わらない。60 秒キャッシュなので、反映は最大 60 秒後。
- `event_meta` を読めないとき（migration 未適用など）は、ログ
  `games_events_meta_query` を残して `meta` 無しの一覧を返す。
- CLI からは `kifu_publish event`（`crates/tools/docs/kifu_publish.md`）。

ロールバックの注意: 外部棋譜を取り込んだ後で、この機能より前の Worker に戻すと、旧版の
レーティング集計は `source` を見ないので外部棋譜の行も読む（集計カーソルより新しい終局時刻の
行は次回の集計で、古い行は次の全履歴 rebuild で）。外部棋譜の対局者が名前由来の legacy ID で
選手一覧に現れ、同じハンドル名の自前対局者とは Elo が合算される。旧版に戻すときは、先に
`DELETE FROM games_search_index WHERE source IN ('wdoor','upload')` で D1 の行だけ消す。
R2 の本文と meta は残るので、新版に戻した後に同じ取り込みを再実行すれば D1 は復元される。
旧版が外部棋譜を集計してしまった場合は、新版に戻してから
`UPDATE player_rating_state SET rebuild_required = 1, data_revision = data_revision + 1`
で全履歴を再集計する。

### 3.3 DO migration 確認

`wrangler deployments list` は migration tag を表示しない。確認手段は 2 つ:

**(a) 初回 deploy ログを見る**

§3.1 / §3.2 の `wrangler deploy` 実行ログに以下のような行が出ていれば apply 済み:

```
- new_sqlite_classes: GameRoom
```

**(b) Cloudflare Dashboard で確認**

[Workers & Pages → 各 worker → Settings → Durable Objects] セクションで
`GameRoom` クラスが SQLite-backed として表示されていれば apply 済み。

DO migration は **同 tag を再 apply しても skip される**ので、`tag = "v1"` の
内容を変更する場合は新 tag (`v2` / `v3` ...) を `wrangler.<env>.toml` に
**追加** する。既存 tag を編集しても無視される。staging / production の
migration 履歴は Worker namespace が独立しているため互いに干渉しない。

### 3.4 DO schema 変更時の dry-run / rollback 手順

GameRoom DO は SQLite-backed で、`state.storage().sql().exec(SCHEMA_SQL)`
([`crates/rshogi-csa-server-workers/src/game_room.rs`](../../crates/rshogi-csa-server-workers/src/game_room.rs)
の `SCHEMA_SQL`) を **DO instance 構築時に毎回 exec する**。一方
`wrangler.<env>.toml` の `[[migrations]]` (§3.3) は DO class / binding
レイヤの migration で、新 SQLite クラスの追加や旧クラスの削除を宣言する。
両者はレイヤが異なる:

| レイヤ                       | 宣言場所                              | apply タイミング              |
|------------------------------|---------------------------------------|-------------------------------|
| DO class / binding migration | `wrangler.<env>.toml` `[[migrations]]` | `wrangler deploy` 実行時 (1 回) |
| DO instance 内 SQLite schema | `SCHEMA_SQL` (`game_room.rs`)         | DO instance 構築のたび        |

§3.3 が前者の forward-only 性を扱うのに対し、本節は後者
(`SCHEMA_SQL`) の dry-run と rollback を扱う。

#### 3.4.1 additive-only contract

`SCHEMA_SQL` は **DO instance 構築のたびに毎回そのまま exec される** ため、
直接書ける DDL は **再 exec で no-op になる冪等な statement** に限定する:

- `CREATE TABLE IF NOT EXISTS <name> ( ... )` のみ許可

以下は `SCHEMA_SQL` への直書き **禁止** (CI で確かめる範囲は §3.4.4 参照):

- `ALTER TABLE ... ADD COLUMN ...`: SQLite では同名 column 存在時に
  `duplicate column name` で fail するため、再 exec の冪等性を満たさない。
  column 追加が必要な場合は `SCHEMA_SQL` ではなく **guarded migration helper**
  で行う (`PRAGMA table_info` で存在確認してから ADD COLUMN するか、
  `try_exec` 相当で duplicate error を握り潰す経路を別レイヤに用意する)。
  helper 経路はまだ未実装で、必要になった時点で別 Issue で設計する。
- `DROP TABLE` / `DROP COLUMN` / `DROP INDEX`
- `ALTER TABLE ... RENAME` / `RENAME TABLE`
- `ALTER COLUMN <col> TYPE ...` 等の column 型変更
- `TRUNCATE` / `DELETE` 等のデータ書換系
- `CREATE INDEX` (今回の contract では未許可。必要になったら測定と
  rollback 方針込みで contract を拡張する)

destructive 変更は **既に各 DO instance に書き込まれた SQLite データを失う**
ため、`wrangler rollback` で Worker code を巻き戻しても schema 側は
戻らない (§3.4.3)。

#### 3.4.2 dry-run 手順

新しい DDL を `SCHEMA_SQL` に追加する PR を作る前に、以下を確認する:

1. **再適用で既存の行が残る**:
   `crates/rshogi-csa-server-workers` で
   `pnpm run test:smoke tests/miniflare_smoke/schema.test.ts` が pass すること。
   新しい DDL が §3.4.1 の許可リストに収まることは差分を読んで確かめる。
2. **空 DO で初回 exec が通る**:
   ```bash
   cd crates/rshogi-csa-server-workers
   vp run dev   # wrangler dev を起動 (Vite+ 非使用時は pnpm run dev)
   ```
   別シェルから新規 `room_id` で `/ws/<room_id>` に接続し、初回 fetch で
   `SCHEMA_SQL` が exec される (`game_room.rs::DurableObject::new`)。
   `wrangler tail` 相当の dev console にエラーが出ないことを確認する。
3. **再接続で再 exec が冪等**:
   `wrangler dev` を一度停止 → 起動し直してから同じ `room_id` で再接続
   する。新 DO instance が構築されて `SCHEMA_SQL` が再 exec される。
   `CREATE TABLE IF NOT EXISTS` のみであれば 2 回目以降の exec は
   no-op になる。エラーになる場合は contract に違反した DDL が含まれて
   いるサインなので、§3.4.1 を再確認する。
   > 同じ `room_id` で接続を切って即再接続しても DO isolate が再利用
   > される可能性があり、必ずしも `new()` が再呼び出しされるとは限らない。
   > 再 exec を確実にするには `wrangler dev` 自体を再起動すること。
4. **新 column / 新 table を読む code パスが NULL safe**:
   `SCHEMA_SQL` に table 追加した PR では、Rust 側の読み取りコードが
   旧 schema (= 当該 table が空 / 旧 row) を読んだときに `None` /
   default 値で動くことを `cargo test -p rshogi-csa-server-workers
   --tests` で確認する。これは §3.4.3 の rollback で必須の前提条件。

#### 3.4.3 rollback の前提条件

**重要**: `wrangler rollback` (§5.1) は Worker code 側の version 巻き戻し
であり、**各 DO instance に既に適用された SQLite schema は undo されない**。
旧 column の追加 (`ALTER TABLE ADD COLUMN`) は DO に残ったままなので、
rollback 先の旧 code もそのまま動かす必要がある。

したがって、rollback で安全に戻すための **本体側の準備** は次の 2 点:

- 新 column は code 上 **NULL safe / optional read** にする。具体的には
  `Option<T>` で受けて `.unwrap_or_default()` などで吸収するか、
  `serde(default)` で旧 row も読めるようにする。
- 旧 code が新 column の存在を許容する (read 時に無視する) こと。
  SQLite は宣言外 column を select 句で参照しなければ自然に無視する
  ため、追加した column を必須参照にしない作りなら追加対応不要。

これらが満たされていれば、`wrangler rollback` で前 version の Worker
code に戻しても、各 DO instance に残った新 schema との不整合は起きない。

#### 3.4.4 additive-only contract の CI での確認

`crates/rshogi-csa-server-workers/tests/miniflare_smoke/schema.test.ts` が、
行の入った DB に `SCHEMA_SQL` を 2 回適用し、エラーにならず `moves` と
`reconnect_clock_credits` の既存の行が残ることを確かめる。DDL の種類は検査しない
ので、§3.4.1 の許可リストに収まることはレビューで確かめる。

#### 3.4.5 破壊的変更が必要な場合 (parallel-run)

どうしても column 削除 / 型変更が必要になった場合、`SCHEMA_SQL` を
直接書き換えるのではなく、以下の **並行運用 (parallel-run) 戦略** を
取る:

1. 新 SQLite クラスを追加 (例: `GameRoomV2`) し、`wrangler.<env>.toml`
   の `[[migrations]]` に新 tag (`v3` 等) で `new_sqlite_classes` を
   追加する。
2. 既存 `GameRoom` クラスは破壊的変更を加えず、新規 room を新クラス
   側に routing する経路を実装する。
3. 既存 DO instance が自然に消化されるのを待つ (1 部屋 = 1 DO instance
   の終局を待つ)。
4. 全クラスからの参照が無くなった段階で旧クラスを `[[migrations]]`
   `deleted_classes` で deprecation する。

blast radius は room 単位 (1 room = 1 GameRoom DO instance) だが、
永続 storage / schema の消滅タイミングを rollback 手順の前提にしない
こと。

#### 3.4.6 D1 `games_search_index` migration

viewer の検索・選手集計が使う `GAMES_SEARCH_DB` は DO 内 SQLite とは別の D1
database である。`wrangler deploy` は `migrations/*.sql` を自動適用しないため、
`.github/workflows/deploy-workers.yml` は各環境の Worker deploy 直前に次を実行する:

```bash
cd crates/rshogi-csa-server-workers
pnpm exec wrangler d1 migrations apply GAMES_SEARCH_DB --remote \
  --config wrangler.staging.toml
pnpm exec wrangler d1 migrations apply GAMES_SEARCH_DB --remote \
  --config wrangler.production.toml
```

migration は既存 row を保持する additive 変更 (`ADD COLUMN` / `CREATE INDEX` /
`CREATE TABLE` / `CREATE TRIGGER`) と、SQL が名前で参照していない索引の差し替え
(`DROP INDEX`) のみとし、旧 Worker が追加 column を無視できるため **migration → Worker deploy** の
順に固定する。migration が失敗した場合 workflow はそこで停止し、新 schema を
前提とする Worker を deploy しない。

手動リリース時も同じ順序で実行する。適用状況は deploy 前に次で確認できる:

```bash
pnpm exec wrangler d1 migrations list GAMES_SEARCH_DB --remote \
  --config wrangler.staging.toml
```

D1 migration 自体は rollback されない。Worker を rollback する場合も追加 column
と index は残置し、修正が必要なら destructive rollback SQL ではなく次番号の
forward migration を追加する。

### 3.5 web client 化時に `WS_ALLOWED_ORIGINS` を追加する

ネイティブ CSA クライアント (`rshogi-csa-client` 等) は Origin ヘッダを送らないため
allowlist 設定に関係なく素通しで対局できる。一方ブラウザ経由（Origin ヘッダ付き）の
WS Upgrade は `WS_ALLOWED_ORIGINS` に完全一致したときだけ通過する（CSRF 防御）。
production / staging を web client 化したくなったら、本節の手順で Origin を追加する。

#### 3.5.1 標準フロー (新規 web client URL を追加)

1. `wrangler.<env>.toml` の `[vars] WS_ALLOWED_ORIGINS` に追加する Origin を CSV で書く。
   既存値が空文字列なら新値で置換、既存値があれば末尾にカンマ区切りで append する。
   例: `WS_ALLOWED_ORIGINS = "https://rshogi.example.com,https://www.rshogi.example.com"`
2. PR を作成し CI (rust-ci.yml) を通過させる。`tests/integration/wrangler_environment_toml_consistency.rs`
   が `[vars]` キーの整合性を gate しているため、key 名のタイポは PR 段階で落ちる。
3. main へ merge すると §4.1 のフロー (staging は自動 / production は dispatch) で
   新値が deploy される。
4. デプロイ後、§3.1 の WebSocket 疎通 smoke check (b) で対象 Origin から 101 Upgrade が
   返ることを確認する。allowlist 外からのリクエストは引き続き 403 で拒否される。

#### 3.5.2 staging 先行検証ルール

新 Origin を production に直接追加するのではなく、必ず staging で先に検証する:

1. `wrangler.staging.toml` に新 Origin を append する PR を作成 (production には触れない)。
2. main merge → staging 自動 deploy → §3.1 staging smoke check で 101 確認。
3. 24 時間程度 staging で実機通電させる (csa_client や手元の web client から接続)。
   「問題なし」の判定基準: §3.1 smoke check (b) で対象 Origin から 101 Upgrade、
   許可外 Origin から 403、`vp exec wrangler tail` でエラー無し、staging で
   1 局以上完走して R2 棋譜が書き出される、の 4 点。
4. 問題なければ `wrangler.production.toml` に同じ Origin を追加する PR を作成し、
   §4.2 の `workflow_dispatch (target=production)` で deploy。

「同一 PR で staging / production 両方を更新」する誘惑があるが、production 単独で問題が
出た場合 (例: subdomain ミスマッチ) に rollback 範囲を staging に限定できなくなるため
**禁止**。staging が過去 1 deploy 以上問題なく稼働している状態で production を進める。

#### 3.5.3 既存接続への影響と無停止性

- **追加 (Origin を `WS_ALLOWED_ORIGINS` に append)**: 既存接続は影響なし。新 Origin から
  の **新規 Upgrade** だけが許可されるようになる。Cloudflare Workers の rolling deploy は
  数秒〜数十秒で全エッジに伝播するが、伝播中の旧版エッジに新 Origin から接続したリクエスト
  は一時的に 403 になる。再接続で解消する。web client 実装側は **指数バックオフ
  (例: 1s/2s/4s で最大 3 回リトライ)** を入れておくと UX 影響を最小化できる。
- **削除 (Origin を `WS_ALLOWED_ORIGINS` から取り除く)**: 既存 WS 接続 (= DO Hibernation
  に乗っている既存対局) は **切れない**。Origin 検査は新規 Upgrade 時にのみ走るため、
  既存対局は終局まで継続できる。新規接続だけが 403 で拒否される。
- **空に戻す (`WS_ALLOWED_ORIGINS = ""`)**: 上記 "削除" と同じ挙動。ブラウザ経由の新規
  Upgrade はすべて 403。ネイティブ CSA クライアントは引き続き素通し。

#### 3.5.4 incident response (allowlist 緊急停止)

ブラウザ経由の悪意ある接続が殺到しているなど緊急停止したい場合:

1. `wrangler.production.toml` の `WS_ALLOWED_ORIGINS = "..."` を `""` (空文字列) に変える PR
   を作成。タイトルに `[incident]` を含めるとレビュー追跡しやすい。
2. CI 通過後 `gh pr merge --squash` で main に入れる。
   ※ CI / Required reviewers 待ちが許容できない緊急度の場合は §5.2 の
   `wrangler rollback` を **先に** 実行してブラウザ接続を即時遮断し、その後 (a)
   経路で repo state を同期させる (§3.5.5(b) と同じ手順)。
3. §4.2 の `workflow_dispatch (target=production)` で即時 deploy (通常の dispatch 経路と同じ)。
4. §3.5.3 のとおり既存対局は切れず、新規ブラウザ Upgrade だけが 403 になる。ネイティブ
   CSA クライアントはこの incident response の影響を受けないため、対局運用の中核は継続できる。
5. 原因解消後、§3.5.1 の標準フローで Origin を再追加する。

#### 3.5.5 rollback (新 Origin が問題を起こした場合)

allowlist 変更後の rollback には 2 経路ある。状況に応じて使い分ける:

**(a) `git revert` 経路 (本節、推奨既定)**: 真実源の `wrangler.<env>.toml` を旧状態に
巻き戻す PR を作成して再 deploy。後続の自動 deploy で再 apply されるリスクがない。

```bash
# 例: 直前の allowlist 変更 commit を revert
git checkout main && git pull
git log --oneline -10   # allowlist 変更 commit の SHA を確認
git revert <commit-sha>
gh pr create --title "revert: WS_ALLOWED_ORIGINS rollback"
# CI 通過 → merge → §4.2 workflow_dispatch で production redeploy
```

**(b) `wrangler rollback` 経路 (§5.2 参照)**: Cloudflare 側の前 version snapshot に
即時で巻き戻す。CI / merge 待ちなしで秒単位で復旧できるが、repo の `wrangler.<env>.toml`
は変更前のまま残るため、次の自動 deploy で再 apply されて元に戻る。緊急避難として
使い、その後 (a) で repo state を同期させる必要がある (§5.3 と同じ手順)。

いずれの経路も §3.5.3 の "削除" 挙動なので既存対局は切れない。新規接続だけが旧 allowlist
基準に戻る。

## 4. 通常運用（自動 deploy）

### 4.1 deploy フロー

```
PR 作成 → CI で fmt/lint/test (rust-ci.yml) と wasm build + smoke (workers-smoke.yml) が全 pass
       ↓
PR merge to main
       ↓
deploy-workers.yml が起動
       ↓
deploy-staging job が起動 (自動):
  credentials check → wasm build → wrangler deploy → smoke check
       ↓
（運用判断で）workflow_dispatch (target=production) を実行
       ↓
deploy-production job が起動:
  credentials check → wasm build → wrangler deploy → smoke check
       ↓
Cloudflare に新版が反映（数秒〜数十秒で全エッジに rollout）
```

各 deploy job は preflight (credentials check) / wrangler deploy / smoke check
を 1 job 内 step として直列実行する設計。`environment:` 宣言を 1 job に集約する
ため Required reviewers を有効化しても **1 dispatch につき 1 回の承認**で済む。

push 時は **staging のみ** 自動 deploy される。production への deploy は
意図的な workflow_dispatch でのみ起動する（仕様上、push trigger では
`deploy-production` job の `if:` 条件が必ず false になり起動不可）。

deploy が trigger される path（`.github/workflows/deploy-workers.yml` 参照）:

- `crates/rshogi-csa-server-workers/**`
- `crates/rshogi-csa-server/**`
- `crates/rshogi-csa/**`
- `crates/rshogi-core/**`
- `Cargo.toml` / `Cargo.lock`
- `.github/workflows/deploy-workers.yml`

これら以外（docs / TCP only crate / 他 workspace member）の変更では deploy は
起動しない。

### 4.2 production への dispatch deploy

[GitHub → Actions → Deploy Workers → Run workflow → Branch: main →
Deploy target environment: **production** → Run]

または CLI から:

```bash
gh workflow run deploy-workers.yml --ref main -f target=production
```

`rshogi-csa-server-workers-production` Environment に Required reviewers を
設定している場合は、deploy job が承認待ち状態になり、reviewer の approve を
経てから実 deploy step が走る。

### 4.3 staging への手動 redeploy

[GitHub → Actions → Deploy Workers → Run workflow → Branch: main →
Deploy target environment: **staging** → Run]

または:

```bash
gh workflow run deploy-workers.yml --ref main -f target=staging
```

通常は push で自動 deploy されるが、Cloudflare 側の障害復旧後に同 commit を
再 apply したい場合などにこの経路を使う。

## 5. Rollback

> ⚠️ rollback には 2 経路ある。**default は `git revert` (§5.1)**。
> `wrangler rollback` (§5.2) は緊急避難用で、Cloudflare 側のみを巻き戻すため
> main 同期 PR を 24h 以内に必ず出すこと。drift detection workflow
> (`cloudflare-drift-check.yml`) が 1 日 1 回 staging の `/health.deployed_sha`
> と main の deploy-trigger commit を突合し、乖離があれば `csa-deploy-drift`
> label の issue を起票する ([Issue #639](https://github.com/SH11235/rshogi/issues/639))。

### 5.1 (default) `git revert` 経路で main を巻き戻す

`wrangler rollback` と異なり、main 上の code 自体を巻き戻すので次の自動 deploy
が同じ壊れたコードを再 apply することはない。staging は merge 直後に自動
deploy されるため staging の `/health.deployed_sha` が revert commit を指せば
復旧完了。production は revert PR merge 後に dispatch deploy で反映する (§4.2)。

```bash
# 1. revert PR を出す
git fetch origin main
git checkout -b revert/<bad-sha> main
git revert <bad-sha>
git push -u origin revert/<bad-sha>
gh pr create --title "revert: <subject>" \
  --body "Reverts <bad-sha>. Refs #<issue>."

# 2. merge 後 staging /health の deployed_sha が revert commit を指すことを確認
curl -fsS https://<staging-host>/health | jq -r .deployed_sha
# => 期待: 上記 revert commit の sha (実際は revert を含む最新 deploy-trigger commit)

# 3. production も同期する場合は dispatch deploy
gh workflow run deploy-workers.yml --ref main -f target=production
```

### 5.2 (緊急避難) `wrangler rollback` で Cloudflare 側だけ巻き戻す

production 障害で **次の deploy を待てない** 場合のみ使用。Cloudflare 側の
version を即時切り替えるが repo 側は変わらないので、24h 以内に必ず §5.1 の
revert PR を出して main を同期する。同期しないと:

- 次の自動 deploy (staging) で同じ壊れたコードが再 apply される
- drift detection workflow が翌日 issue を起票する
- production は次の dispatch deploy で壊れた版が再投入される race が残る

#### 5.2.1 直前 version に戻す

```bash
cd crates/rshogi-csa-server-workers

# staging
vp exec wrangler rollback --config wrangler.staging.toml

# production
vp exec wrangler rollback --config wrangler.production.toml
```

確認 prompt が出るので `y` で確定。Cloudflare 側で前 version に切り替わる
（数秒で反映）。完了したら直ちに §5.1 の revert PR フローに進む。

#### 5.2.2 特定 version に戻す

```bash
vp exec wrangler deployments list --config wrangler.<env>.toml
# Version ID をコピー

vp exec wrangler rollback <version-id> --config wrangler.<env>.toml
```

### 5.3 Rollback 後の repo state 同期 (drift 検知)

`.github/workflows/cloudflare-drift-check.yml` が **staging のみ** を 1 日 1 回
監視する:

- `/health` JSON の `deployed_sha` (deploy 時に CI が注入した
  `DEPLOY_TRIGGER_SHA` = `git log -1 --format=%H -- <deploy-trigger paths>`) と、
  main 上の同 path リストでの最新 commit を比較
- 乖離があれば 5 分待って再 fetch (Cloudflare の rollout 伝播 lag を吸収)
- それでも乖離があれば `csa-deploy-drift` label の open issue を 1 件持つ
  (なければ新規作成、あれば comment 追記)

> 💡 比較対象に `origin/main` HEAD ではなく **deploy-trigger path に触れた最新
> commit** を使うのは、docs-only commit が main HEAD にあっても false positive
> にならないため。`deploy-workers.yml` の `push.paths` と同じリストを drift
> workflow / `Compute DEPLOY_TRIGGER_SHA` step で揃えるのが整合の前提
> (path 変更時は両 workflow を同 PR で更新する)。

issue が立った場合の対処:

1. issue 本文の `git log <actual>..<expected>` で main 上に積まれた未 deploy
   commit を確認
2. §5.1 の revert PR が必要か判断 (rollback 後の同期忘れなら revert で前進)
3. revert PR merge 後、staging の `/health.deployed_sha` が一致することを確認
4. drift issue を close

`cloudflare-drift-check.yml` は `csa-deploy-drift` label を `gh label create`
で idempotent に確保するため、初回 cron 実行で label が自動作成される (repo
設定で事前作成しておいても良い)。

### 5.4 production の手動 drift 同期確認

production は `workflow_dispatch` でしか deploy されないため自動 drift 監視
の対象外。`wrangler rollback` を production に対して使った後は、main 同期
PR を merge した時点で **手動** で以下を確認する:

```bash
# Cloudflare 側 current version の sha (deployment 一覧から最新)
cd crates/rshogi-csa-server-workers
vp exec wrangler deployments list --config wrangler.production.toml

# production /health の deployed_sha と main の deploy-trigger commit を突合
curl -fsS https://<production-host>/health | jq -r .deployed_sha
git log -1 --format=%H origin/main -- \
  crates/rshogi-csa-server-workers \
  crates/rshogi-csa-server \
  crates/rshogi-csa \
  crates/rshogi-core \
  Cargo.toml Cargo.lock .github/workflows/deploy-workers.yml
# 上記 2 つが一致していれば同期 OK。乖離があれば dispatch deploy を流す。
```

production を自動 drift 監視に乗せたくなったら
`cloudflare-drift-check.yml` に第 2 job を追加する。第 1 版で staging only に
した理由は dispatch deploy のみで自動再 apply の race が起きにくく、頻度が
低いため。

> ⚠️ DO schema 変更 (`SCHEMA_SQL`) を含む rollback の場合、Worker code は
> 戻っても各 DO instance に既に適用された SQLite schema は **戻らない**。
> 詳細と対処は §3.4.3 を参照。

### 5.5 自動 deploy job が途中で失敗したとき

CI 上の deploy job が失敗 (`wrangler-action` が non-zero) した場合、Cloudflare
側の状態は **失敗時点まで進んでいる可能性** がある（一部 binding 更新だけが
反映された等）。以下の順で復旧する:

1. **失敗ログを確認**
   - GitHub Actions の job log を一読し `Error:` 行で原因を切り分ける
   - `Authentication error (10000)`: §6.3 の token 系
   - `R2 bucket not found`: §6.3 の bucket 系
   - `Migration tag conflict`: §3.3 の migration 同 tag 再 apply（変更が apply
     されたかどうかを Dashboard で確認、必要なら新 tag で出し直す）

2. **Cloudflare 側の現在 version を確認**
   ```bash
   cd crates/rshogi-csa-server-workers
   vp exec wrangler deployments list --config wrangler.<env>.toml
   ```
   最新 version が deploy job 開始 **前** のものなら未反映 → 再実行で OK。
   deploy job 中の途中 version になっていたら次へ。

3. **不整合状態の場合は §5.2 (`wrangler rollback`) の手順で安定 version に rollback**
   その後 §5.1 (`git revert`) で main 側を同期する。

4. **修正 commit or 同 commit の workflow 再実行**
   - 設定値の問題 (token / secrets / toml) は修正 commit を main に通す
   - 一過性 (network / Cloudflare 側の障害) なら `gh workflow run` で同 commit を再試行

5. **wrangler tail でクライアント影響を観察**
   ```bash
   vp run tail:staging   # or vp run tail:prod
   ```
   既存接続が切れていないか / 新規接続が成立しているかを確認してから運用復帰。

> 💡 deploy job は staging / production それぞれ別 `concurrency.group` で
> serialize される。失敗 job を放置して次の merge を進めると、同環境の deploy
> が後ろで待つ。失敗の追加調査が必要なら GitHub Actions 画面で当該 deploy job
> を **手動 cancel** してから次に進めること。

## 6. 監視 / トラブルシューティング

### 6.1 ログを見る

```bash
cd crates/rshogi-csa-server-workers
vp run tail:staging   # staging   (Vite+ 非使用時: `pnpm run tail:staging`、§1 末尾参照)
vp run tail:prod      # production (Vite+ 非使用時: `pnpm run tail:prod`)
```

`console_log!` 出力 + 例外が realtime で流れる。終局後の R2 PUT 失敗等は
ここで観測できる。

> ⚠️ 現状は文字列ログのみ。`game_id` 等の構造化フィールドを `wrangler tail`
> で grep / filter できる JSON 形式への移行は未対応（§6.4 参照）。

### 6.2 メトリクスを見る

[Cloudflare Dashboard → Workers & Pages → 各 worker → Metrics]

Requests / errors / CPU time / WS connections 数等。詳細指標 (P99 レイテンシ
等) は §6.4 参照。

### 6.3 よくある問題

#### deploy 失敗: `R2 bucket not found`

- `wrangler.<env>.toml` の `bucket_name` が誤っている、または bucket が
  Cloudflare 上に未作成
- 対処: §2.1 の `vp exec wrangler r2 bucket create` を実行、または toml 側を修正

#### deploy 失敗: `Authentication error (10000)`

- 該当 environment の `CLOUDFLARE_API_TOKEN` の permission 不足、または期限切れ
- 対処: §2.2 で token を再作成し permissions を確認、Environment secret を更新

#### deploy 成功するが対局できない

- DO migration が apply されていない（最初の deploy で必ず apply される）
- `[vars] WS_ALLOWED_ORIGINS` が空 or 誤った Origin → ブラウザ経由（Origin 付き）の
  WS Upgrade が 403（ネイティブ CSA クライアントは Origin 欠落で素通し継続）
- 対処: §6.1 の `vp run tail:*` で wrangler tail を見ながら client から接続して
  4xx/5xx を観測

#### Hibernation が効かない

- `state.accept_web_socket()` 経由でなく標準 WS API を使っているケース
  （現実装では使っていないので発生しない想定）
- DO instance が active connection を持ち続けると Hibernation には入らない
  → 設計通りの挙動

#### 自動 deploy が起動しない

- 該当 environment の credentials check step が `can_deploy=false` を出力して
  後続 step が skip されている → §2.4 の Environment secrets を確認
- push の path filter に該当しない → §4.1 の path リストを確認
- production が動かない → これは設計通り。production は `workflow_dispatch`
  でのみ起動する（§4.2）

### 6.4 改善ポイント（未実装）

順序は要件発生に応じて別 PR で着手する:

- **Miniflare smoke E2E ハーネス**: `wrangler dev` 経由で WS Upgrade →
  対局成立 → 終局 → R2 棋譜出力までを自動 smoke test 化する
- **wrangler 3 → 4 系への migration**: deploy 時に `▲ [WARNING] The version
  of Wrangler you are using is now out-of-date` 警告が出る。3.x の EOL を
  見据えて 4 系へ上げる（破壊的変更の確認後）
- **Workers structured logging**: `console_log!` 文字列出力を `game_id` /
  `conn_id` 等の構造化 JSON に置き換え、`wrangler tail` で grep / filter
  可能にする（§6.1 のログ整備）
- **詳細メトリクス**: P99 指し手レイテンシ等の SLO 観測を負荷試験ハーネスと
  合わせて Cloudflare Analytics + 別経路で導入（§6.2 のメトリクス整備）

## 7. 設定ファイル比較

| File | 用途 | 管理 | 環境固有の値（`name` / R2 bucket） | `[vars]` で持つ値 |
|---|---|---|---|---|
| `wrangler.toml.example` | local 開発・新規メンバー向け template | Tracked | — | 公開値（`SHARED_PUBLIC_VARS_KEYS`）+ local 専用 placeholder（`LOCAL_DEV_ONLY_VARS_KEYS`、例: `ADMIN_API_TOKEN`）|
| `wrangler.toml` | 各開発者の local 個人設定 | Gitignored | — | `.example` 由来 |
| `wrangler.staging.toml` | CI 自動 deploy 用 staging 設定 | **Tracked**（§3.1 参照）| `name = "rshogi-csa-server-workers-staging"`、R2 bucket は `rshogi-csa-{kifu,floodgate-history}-staging` | 公開値（`SHARED_PUBLIC_VARS_KEYS`）のみ。`LOCAL_DEV_ONLY_VARS_KEYS` は **書かない**（§2.5 で secret 化） |
| `wrangler.production.toml` | CI dispatch deploy 用 production 設定 | **Tracked**（§3.2 参照）| `name = "rshogi-csa-server-workers"`、R2 bucket は `rshogi-csa-{kifu,floodgate-history}-prod` | 公開値（`SHARED_PUBLIC_VARS_KEYS`）のみ。`LOCAL_DEV_ONLY_VARS_KEYS` は **書かない**（§2.5 で secret 化） |

`wrangler.staging.toml` / `wrangler.production.toml` を tracked にしている理由は、
bucket 名 / `WS_ALLOWED_ORIGINS` / 時計設定など **機密でないがインフラ仕様として固定
したい値** を全員で共有するため。秘匿情報（API token / account_id /
`ADMIN_API_TOKEN`）は GitHub Environment secrets（CI 認証用）または Cloudflare
Worker secret（runtime 用）経由で注入し、本ファイルに直接書かない。

整合性 test:
- `tests/integration/wrangler_template_consistency.rs`: `wrangler.toml.example` の `[vars]` が
  `SHARED_PUBLIC_VARS_KEYS ∪ LOCAL_DEV_ONLY_VARS_KEYS` と双方向に一致することを assert
- `tests/integration/wrangler_environment_toml_consistency.rs`: `wrangler.staging.toml` /
  `wrangler.production.toml` の `[vars]` が `SHARED_PUBLIC_VARS_KEYS` 単独と一致し、
  かつ `LOCAL_DEV_ONLY_VARS_KEYS` の各キーが含まれていないことを assert
  （secret 経路の前提を gate）。

## 591 hotfix deploy 手順 (#601 配線前の手動手順)

[Issue #591](https://github.com/SH11235/rshogi/issues/591) の partial fix (新規対局で `Reconnect_Token:` 拡張行の配布を
`RECONNECT_GRACE_SECONDS` の値に応じて gate する) を deploy する際の追加手順。

### 過渡期 in-flight 対局の影響範囲

本 hotfix は **新規 `start_match` 経由の対局で確定的に `reconnect_rejected`
ABNORMAL を解消** するが、deploy 直前から進行中の対局は引き続き
`PersistedConfig.{black,white}_reconnect_token = Some(...)` を保持しており、
deploy 後の WS 切断で旧 bug を踏みうる。

worst case 対局時間 (production CLOCK 設定 `countdown` + `total_time_sec=600`
+ `byoyomi_sec=10` + `max_moves=256`):

- 両者がほぼ全 main time を使い切り、`max_moves` 上限まで byoyomi 上限 (10 秒/手) を消費するケース
- `total_time_sec × 2 + byoyomi_sec × max_moves = 600 × 2 + 10 × 256 = 1200 + 2560 = 3760 秒 ≈ 約 63 分`
- 実運用ではほとんど到達しないが timeout 設計の上限根拠として用いる。典型値は 25〜30 分

### deploy 前確認手順

1. `curl https://rshogi-csa-server.sh11235.com/api/v1/games/live` で in-flight
   対局が無いことを確認
2. live が空なら `wrangler deploy` 実行 (CI workflow_dispatch でも同じ)
3. live が残っている場合は終局を待ってから deploy する (smoke 用途のみで通常は
   数件以内に収まる想定)

### graceful drain は未配線 (→ §12 で best-effort drain 配線済)

`wrangler deploy` で進行中の DO instance を「対局終了後にだけ replace する」
真の graceful drain は Workers の制約上配線できない (DO state を新 isolate に
migrate する公式経路がないため)。代わりに **§12 で best-effort drain (deploy
前に in-flight 対局がゼロになるまで待機する経路) を自動化** している。Issue
#601 で workflow_dispatch + script 化済 (本節の「手動 curl で live API を見る」
旧手順は §12.2 の自動化経路に置き換わった)。

### AGREE 待ち state 残存の制限

Workers DO 側に AGREE 待ち TTL 未配線 (followup-H で対応予定)。AGREE 待ちの
まま stuck した対局は live API に出ないが DO 上に残る。本 hotfix は AGREE
後の対局のみ救済する点に留意。

### `RECONNECT_GRACE_SECONDS` の env 上げ前の前提

production の `RECONNECT_GRACE_SECONDS` を `0 → 30` に上げる (= reconnect
protocol の本格有効化、[Issue #591](https://github.com/SH11235/rshogi/issues/591) の Expected 完了条件 (1)) は **followup-C
完了後でないと安全でない**。理由は現状 `PersistedConfig.reconnect_grace_ms`
が永続化されておらず、deploy 直前から in-flight だった対局の grace 値が
`websocket_close` 時に新 env 値で上書きされる race を持つため (旧 token と
新 grace の組合せで未定義挙動)。

followup-C で `PersistedConfig` に grace 値を永続化し、`websocket_close` 側
が env でなく persisted config を読む経路に切り替えてから初めて env 値の
昇格が安全になる。具体順序は以下:

1. followup-A: `enter_grace_window` の alarm tag↔body 整合 + cleanup 集約
2. followup-B: 2 段 put / delete / set_alarm の transaction 化 (worker 0.8.1
   transaction API)
3. followup-C: `PersistedConfig.reconnect_grace_ms` 永続化
4. followup-D: `PendingAlarmKind::TurnDeadline` variant 追加
5. followup-E ([Issue #591](https://github.com/SH11235/rshogi/issues/591) 完了条件): `RECONNECT_GRACE_SECONDS=30` +
   `ALLOW_FLOODGATE_FEATURES=true` への昇格

### deploy 後の確認

`csa-smoke` skill で 1 局走らせ、以下を確認:

- production: `Game_Summary` 内に `Reconnect_Token:` 行が **出ない**
- production: 対局途中で client を切断しても `LOGIN:incorrect reconnect_rejected`
  ループに入らず、`#ABNORMAL` で素直に終局する
- staging: `RECONNECT_GRACE_SECONDS=30` で運用している場合は `Reconnect_Token:`
  行が **出る** (= 既存 reconnect 経路の無回帰確認)

## 12. deploy drain (best-effort)

production deploy 直前に live (進行中) 対局がゼロ件で安定するまで待機する経路。
[Issue #601](https://github.com/SH11235/rshogi/issues/601) で配線済。staging は canary 用途 (`main` push 自動 deploy) のため
drain 対象外。

### 12.1 設計

- **Best-effort drain**: drain 観測完了 (= 例えば `live_games.length == 0` を 3
  回連続観測) の **後** に `wrangler deploy` upload が始まるまでの数秒間に新規
  `start_match` が走った場合、その対局は deploy 中の DO version cutover を踏む
  (= 対局が壊れる可能性が残る)。Workers は traffic gate を提供しないため、本経路
  では race window の完全排除はできない。「graceful drain」ではなく
  **"best-effort drain"** として doc / log で表記する。
- 真の graceful drain (進行中対局を新 isolate に migrate) は Workers 制約上
  実装不能。drain 完了 → `wrangler deploy` upload 開始までの race window を
  完全排除する admission freeze (maintenance flag 経由の二段 deploy 等) は
  2026-05-10 時点で **不採用** と判定 ([Issue #634](https://github.com/SH11235/rshogi/issues/634))。詳細・将来 trigger は §12.1.1 / §12.1.2 を参照。
- 最低 drain 検出時間 = `poll_interval_sec × require_stable_zero` (default 設定
  では `30s × 3 = 90s`)。R2 list の eventual consistency を緩和するためのバッファ。
- worst case 待機: `先手の総持ち時間秒 + 後手の総持ち時間秒 + byoyomi_sec × max_moves`
  （先後指定を省略した場合は `total_time_sec × 2 + byoyomi_sec × max_moves`）
  (production CLOCK 設定で `600 × 2 + 10 × 256 = 3760s ≈ 63 分`) + 余裕で 3900s
  を default に設定。

#### 12.1.1 admission freeze の判定 (2026-05-10, [Issue #634](https://github.com/SH11235/rshogi/issues/634))

drain 完了から `wrangler deploy` upload 完了までの数秒〜十数秒の race window
を完全排除するには、deploy 開始時に新規 `start_match` を一律拒否する
admission gate (案 A: Worker 全体 maintenance flag / 案 B: cron で
`admission_freeze` flag を timed gate) を導入する必要がある。

**2026-05-10 時点の判定: C 案 (現状維持 + doc 明示) を採用**。

- **判断根拠**: rshogi-csa-server-workers は Floodgate 相当の個人運用前提
  (同時 ~100 対局 / 10 LOGIN_LOBBY/sec を想定 peak、[Issue #632](https://github.com/SH11235/rshogi/issues/632) で確定)。
  この負荷帯では race window に LOGIN が衝突する確率は ops 観測上
  無視できる程度であり、admission gate を入れる ops コスト (二段 deploy /
  flag 配線 / 解除忘れ事故) のほうが大きい。
- **race window 中の被害想定** (worst case):
  - drain 直後 〜 `wrangler deploy` upload 完了までの数秒〜十数秒に
    新規 LOGIN/`start_match` が来た場合、対象 isolate が deploy 中の cutover を
    踏む。観測される現象は LOGIN 応答が 502 / WebSocket close、
    あるいは `start_match` 直後の最初の DO write で transient error。
  - 既存対局は `Issue #601` の drain 観測で zero 安定後 + worst case 63 分の
    余裕を取っているため race window では基本踏まれない。本判定の被害想定は
    「新規対局者の LOGIN 失敗」までで、進行中対局の破壊は対象外。
  - 個人運用前提の現 peak (10 LOGIN_LOBBY/sec) と race window (10 秒、案 A/B 不採用時の
    上限) を仮定すると、1 deploy あたりの衝突 LOGIN 期待値は
    `10 LOGIN_LOBBY/sec × 10 秒 = 100 件/deploy` (= 衝突上限)。
    月間期待値は **deploy 頻度に線形** (例: 月 1 回 deploy → 100 件/月、週 1 回 →
    約 400 件/月、日 1 回 → 約 3000 件/月)。**本判定は月 4 回 (週 1 回) 以下の
    deploy 頻度** を前提とし、**400 件/月** までを許容上限と置く。これを
    超える deploy 頻度に変わった場合は次項の trigger で再評価する。
    LOGIN 失敗時のリトライは csa-client 側で標準対応済 ([PR #683](https://github.com/SH11235/rshogi/pull/683))。
- **将来再検討の trigger**:
  1. [Issue #632](https://github.com/SH11235/rshogi/issues/632) Phase 1 の実測で peak が
     「同時 ~100 対局 / 10 LOGIN_LOBBY/sec」を継続的に上回った場合
  2. [Issue #625](https://github.com/SH11235/rshogi/issues/625) の alert で deploy
     起因の LOGIN 失敗 (5xx burst) が ops 観測され、被害が許容上限 (月 400 件/月)
     を超えた場合
  3. **deploy 頻度が月 4 回 (週 1 回) を超えた場合** (前述の月間期待値計算が
     成り立たなくなり、許容上限を超える前提に変わるため)
  4. 上記いずれかが発生したら新規 issue を起票して案 A / B のいずれかを実装。
     本節の判定は **その時点の peak / 観測実績 / deploy 頻度で再評価** すること。

#### 12.1.2 将来 trigger 用に保留する案 A / B

12.1.1 の trigger に到達した時点で実装候補となる案を doc 上に保持する。
**現時点では実装しない**。

- **案 A: Worker 全体 maintenance flag**
  - `wrangler.production.toml` の `[vars]` に `MAINTENANCE_MODE` を追加し、
    `wrangler deploy --var MAINTENANCE_MODE:true` で 1 step pre-deploy →
    drain 観測 → 本 deploy (`MAINTENANCE_MODE` 解除) の二段化。
  - LobbyDO / GameRoom DO は LOGIN 受信時に flag を読み、freeze 中は
    `#LOGIN:incorrect maintenance_mode` で拒否。
  - **長所**: 配線が単純 (env 変数 1 つ + DO 内分岐)。**短所**: 解除忘れで
    permanent down リスク、deploy 失敗時の rollback で MAINTENANCE_MODE が
    生き残る事故。
- **案 B: cron で `admission_freeze` flag を timed gate**
  - deploy GH Actions 開始時に R2 / KV へ `admission_freeze=<expires_at>` を put、
    LobbyDO / GameRoom が LOGIN 時に flag を確認、`expires_at` 経過で自動失効。
  - **長所**: 解除忘れ事故が起きにくい (TTL ベース)。**短所**: R2 / KV
    eventual consistency により freeze 開始と解除が即時反映されない可能性 (案 A より
    race window が長くなるケースもある)。

両案とも 1 PR で実装できる規模だが、二段 deploy 化により deploy workflow の
所要時間と ops UX (force_deploy 経路の影響範囲、staging との整合性等) が
変わる。trigger 到達時に再度 trade-off を整理してから着手すること。

### 12.2 ローカル手動 deploy 経路

```bash
LIVE_URL="https://rshogi-csa-server.sh11235.com/api/v1/games/live"
bash scripts/check-csa-drain.sh \
  --live-url "$LIVE_URL" \
  --max-wait-sec 3900 \
  --poll-interval-sec 30 \
  --require-stable-zero 3 \
  && (cd crates/rshogi-csa-server-workers && pnpm wrangler deploy --config wrangler.production.toml)
```

script の引数 / 終了コード仕様は `scripts/check-csa-drain.sh --help` 参照。
exit 0 = drained, 1 = timeout, 2 = fetch error, 3 = usage error。

### 12.3 CI workflow_dispatch 経路

`gh workflow run deploy-workers.yml -f target=production` で起動。`production`
job が `actions/checkout@v5` 後に `Drain in-flight games (production)` step
を実行する。

#### 関連 inputs

| input | type | default | 用途 |
|---|---|---|---|
| `target` | choice | `staging` | `production` 選択で本経路 |
| `force_deploy` | boolean | `false` | drain step を bypass (緊急 hotfix 用) |
| `force_deploy_reason` | string | `''` | `force_deploy=true` 時に必須。空 reject |
| `drain_max_wait_sec` | number | `3900` | drain 待機上限 (≈65分) を per-deploy override |

#### 必須 environment variable

GitHub Environment `rshogi-csa-server-workers-production` の variables に
`WORKERS_DRAIN_URL` を登録 (例: `https://rshogi-csa-server.sh11235.com/api/v1/games/live`)。
未設定で production deploy を起動すると drain step が `::error::` で fail する
(staging job は drain step を持たないため変数も不要)。

#### `force_deploy` 利用時

- `force_deploy=true` && `force_deploy_reason=''` で起動すると `Validate
  force_deploy reason` step が早期 fail。billed minutes を浪費しない。
- 通過時は Step Summary 1 行目に `> ⚠️ FORCE DEPLOY (drain bypassed): <reason>`
  banner が表示され、`::warning::` で workflow log にも reason が残る。
- 月次で振り返りやすくするため、reason には issue / incident 番号を含めるのが望ましい。

### 12.4 trouble shooting

#### drain が `drain_max_wait_sec` まで完了しない (exit 1)

1. live API を直接 curl して居残っている対局を確認:
   ```bash
   curl -s "$LIVE_URL" | jq '.live_games[] | {game_id, started_at_ms}'
   ```
2. game_id ごとに残対局時間を見積もる (`started_at_ms` + worst case 63 分 が deadline)。
3. 真に対局中なら deadline まで待つ。stuck (AGREE 待ち TTL 未配線、[Issue #600](https://github.com/SH11235/rshogi/issues/600) 対象)
   と判断したら DO 個別 reset 手順 (本節は別 issue で配線予定) または
   `force_deploy=true` + `force_deploy_reason="stuck DO during deploy drain"` で先に進める。

#### drain step が fetch error (exit 2) で fail

- `WORKERS_DRAIN_URL` の URL を `curl` で直接叩き、5xx か network 到達不能か判別。
- viewer API 自体が壊れている場合は live API 復旧を優先 (drain も観測手段として
  使えなくなる)。緊急性が高ければ `force_deploy=true` で先に deploy して、別途
  observability を立て直す。

#### drain step に query string 警告 (exit 3)

- `WORKERS_DRAIN_URL` がフルパスで `?cursor=...` 等を含んでいないか確認。script
  は path 末尾 (`/api/v1/games/live`) を渡す前提で、cursor 等の query string は
  内部で append する。

### 12.5 concurrency 注意

- production への `workflow_dispatch` を drain 中 (例: 50 分経過済) に追加で
  叩くと、`concurrency.group: deploy-workers-production` + `cancel-in-progress:
  false` の組合せで後続 dispatch は **queue されて累積待機** になる
  (= 65 分 × 2 dispatch で最大 130 分先まで待つ)。
- 緊急 hotfix が必要な場合は drain 中の dispatch を一旦キャンセル
  (`gh run cancel <run-id>`) してから `force_deploy=true` で再 dispatch するのが
  早い。

### 12.6 staging が drain 対象外な理由

- staging は `main` push 自動 deploy + 手動 dispatch の canary 用途。本番対局を
  載せない設計。
- もし staging に drain を入れると毎 PR merge ごとに最大 63 分 main push が
  block され、CI feedback loop が壊れる。
- staging の役割と矛盾するため `deploy-staging` job には drain step を入れず、
  `WORKERS_DRAIN_URL` も staging Environment には登録しない。

## 13. DO storage 喪失時の運用方針 ([Issue #628](https://github.com/SH11235/rshogi/issues/628))

進行中対局・AGREE 待ち state・grace registry・challenge registry・未 export
moves は **GameRoom / LobbyDO の SQLite-backed DO storage にしか存在しない**
(R2 へは終局後の棋譜のみ書き出される。`crates/rshogi-csa-server-workers/src/persistence.rs`)。
DO storage を喪失したシナリオでの運用方針を本節で確定する。

### 13.1 想定される喪失シナリオ

- Cloudflare account レベルの障害 / 誤操作で DO instance が削除された
- DO migration の `delete_classes` 等の誤適用 (本リポは additive-only contract
  §3.4.1 で防御するが、手動 wrangler 操作で破ったケースを想定)
- DO storage の SQLite が破損して `state.storage().sql()` が永続的に失敗する
- Cloudflare 側の地域 incident で DO instance が再起動しても state が復元
  されない (公式 SLA 上は極めて稀だが、ゼロではない)

### 13.2 採用方針: 喪失時は未完局を一律 abort

**snapshot / PITR (Point-in-Time Restore) は
実装しない。DO storage を喪失した場合、未完局は一律 abort 扱い**。

| 対象 | 喪失時の扱い |
|---|---|
| 進行中対局 (move 1 件以上) | resign-equivalent でクリーンアップ。両対局者へは disconnect / WS close で通知 |
| AGREE 待ち (LOGIN 完了 / START 前) | 対局成立せず破棄。再 challenge 必要 |
| grace registry / challenge registry | 全消失。新規 challenge から再開 |
| 終局済み対局の棋譜 | R2 (`KIFU_BUCKET`, `FLOODGATE_HISTORY_BUCKET`) に既に書込済なら無事 |
| 未 export moves (終局直後の R2 write 失敗等) | 復旧不能。データ喪失 |

### 13.3 採用判断の根拠

- **対象が個人運用**: rshogi-csa-server-workers は Floodgate 相当の個人運用前提
  (#632 で確定: 同時 ~100 対局 / 10 LOGIN_LOBBY/sec が想定 peak)。喪失頻度は
  極稀 (Cloudflare 公式 SLA + 自前運用の合算で年 1 回未満を想定) で、未完局
  abort の被害も 1 回数百対局以下。
- **snapshot コストが見合わない**: R2 への periodic shadow write (案 1) /
  append-only mirror (案 2) は実装複雑度・R2 ops 消費・障害時 race の取り扱い
  すべてが run-time コストになる。喪失頻度が極稀な前提では cost > benefit。
- **観測経路は #625 で配線**: 喪失自体の検知は [Issue #625](https://github.com/SH11235/rshogi/issues/625) で alert 配線
  予定 (DO error rate / live-games count の急減 等)。検知後は本節の手順で
  運用復旧する。

中期的に喪失頻度が観測実績で上がった場合のみ、別 issue で snapshot 方式を
再検討する (本判定の trigger は #625 alert 結果 / 実 incident 報告)。

### 13.4 喪失検知 → 復旧手順

1. **検知**: [Issue #625](https://github.com/SH11235/rshogi/issues/625) の alert (DO error rate / live-games
   count 急減 / `/api/v1/games/live` 5xx burst) または対局者からの報告。
2. **対局者への一次連絡**: 公開チャンネル (Floodgate 相当の運用なら専用
   Slack / Discord / 告知 page) で「DO storage 喪失により未完局を abort 中」を
   告知。可能なら影響時刻範囲を併記。
3. **DO instance の状態確認**:
   ```bash
   # 進行中対局が API 上見えるか
   curl -s "https://rshogi-csa-server.sh11235.com/api/v1/games/live" | jq
   # DO 側が応答しているか (room_id を 1 件試す)
   # ※ websocat 未インストールなら `cargo install websocat` で入れる。
   #   本コマンドは WS 到達性の確認のみで、DO state (対局データ) の健全性は判定不可
   websocat "wss://rshogi-csa-server.sh11235.com/ws/<room_id>"
   ```
4. **復旧**:
   - 部分的喪失 (一部 DO instance のみ): 該当 instance に `start_match` してきた
     対局のみ abort 通知。空の DO state から再開で OK。
   - 全面喪失: 新 DO migration tag (`v<N+1>`) で空 schema 再構築 (§3.4 手順)。
     全未完局を一斉 abort、対局者へは再 challenge を案内。
5. **`live-games-index/` の手動掃除** (DO loss では必須):
   - DO 喪失 → 未完局 abort では `kifu-by-id/<id>.meta.json` (= 終局済み判定キー、
     §0 §551) が put されないため、cron `run_live_orphan_sweep` (`backfill.rs`) は
     該当 entry を削除しない。`/api/v1/games/live` と deploy drain (§12) で
     stale な対局として残り続ける。
   - 影響範囲の `game_id` を特定したら、R2 から該当 entry を直接削除する:
     ```bash
     # 影響 game_id を抽出: cutoff_ms = DO 喪失発生時刻 (epoch ms)、それ以前に
     # 開始 (started_at_ms < cutoff_ms) した対局が abort 対象 (= 喪失時に進行中)
     curl -s "https://rshogi-csa-server.sh11235.com/api/v1/games/live" \
       | jq -r '.live_games[] | select(.started_at_ms < <cutoff_ms>) | .game_id'
     # 各 game_id に対応する live-games-index key を計算 (started_at_ms から prefix 構築)
     # 詳細は live_games_index::live_games_index_key を参照
     # KIFU_BUCKET の実 bucket 名は wrangler.{production,staging}.toml の
     # `[[r2_buckets]]` (binding = "KIFU_BUCKET") の `bucket_name` を参照
     wrangler r2 object delete <KIFU_BUCKET>/live-games-index/<inv-key>-<game_id>.json
     ```
   - 代替手段: 影響 `game_id` の abort 用 `kifu-by-id/<id>.meta.json` を手動 put して
     cron sweep (15 分以内) に削除させる。abort 専用 meta フォーマットは未配線のため、
     現状は **手動 R2 delete を推奨**。
6. **事後**: incident report を `docs/csa-server/incidents/<date>_do_loss.md` に
   起票 (本ディレクトリは未作成 = 必要時に新規作成、`git` は空ディレクトリを
   追跡しないため事前生成は不要) し、再発防止 (snapshot 再検討 / migration
   ガード強化 / abort meta 自動 put 経路の整備等) を判定する。

### 13.5 対局者への事前期待値共有

- 「対局中の Cloudflare 障害 / DO 喪失時は未完局が abort される」を対局参加
  説明 (公開 doc / runbook / Floodgate 告知 page) に明記する。
- snapshot による途中再開は **意図的に提供していない** ことを併記
  (snapshot は cost vs benefit で本運用規模では見送り、と記載)。
- 終局済み対局の棋譜 (R2 backup) は本節の喪失対象外。R2 backup 戦略は
  [Issue #624](https://github.com/SH11235/rshogi/issues/624) (R2 lifecycle / 同アカウント内 backup bucket) を参照。

### 13.6 将来の snapshot 再検討トリガー

以下のいずれかが観測されたら本判定を再評価し、snapshot 方式 (R2 shadow write
/ append-only mirror) を別 issue で起票する:

1. DO 喪失 incident が 1 件でも実際に発生し、abort された対局数が許容超 (基準:
   月 10 対局以上)
2. [Issue #625](https://github.com/SH11235/rshogi/issues/625) の alert で「DO state 異常」イベントが頻発 (月 5 件以上)
3. peak 負荷が #632 想定 (10 LOGIN_LOBBY/sec) を継続的に上回り、未完局 abort
   1 回あたりの影響対局数が **20 件以上** に達するか、または
   `live-games-index/` 手動削除 (§13.4 step 5) の運用負荷が **月 30 分以上**
   になった場合

## 14. R2 棋譜バックアップと復元

同じ Cloudflare アカウントの別 R2 bucket に、棋譜とメタ情報を版付きで保存する。
primary の誤削除・上書きから復旧するための仕組みであり、アカウント全体の喪失や
設定変更権限を持つ管理者による保護解除には対応しない。別アカウントや外部保管は含まない。

`KIFU_BACKUP_BUCKET` が未設定なら機能は無効で、管理 API は `enabled: false` を返す。
production / staging の Wrangler 設定には binding を追加していない。
`wrangler.toml.example` のローカル用 binding と、Pulumi の opt-in 宣言を用意している。
**実 bucket の作成・lock の適用確認・初回全件コピー・復元訓練を済ませるまでは、保護済みとして扱わない。**

初回は [有効化手順](#143-有効化と-lifecycle)、有効化後の状態確認・コピー再開・復元は
[CLI と復元手順](#144-cli-と復元手順) を参照する。

### 14.1 保存範囲と保護 prefix

| bucket / prefix | 内容 | 更新・削除の扱い |
|---|---|---|
| primary `YYYY/MM/DD/<id>.csa` | native 対局の棋譜本体 | 終局 export と再試行。外部取り込みでは作成しない |
| primary `kifu-by-id/<id>.csa` / `<id>.meta.json` | 本体とメタ情報 | export、repair、外部取り込みの `force` で更新され得る |
| primary `games-index/` | 終局 index | meta から生成。外部取り込みの `force` は旧 index を削除する |
| primary `live-games-index/` | 進行中 index | 終局・orphan sweep で削除する |
| primary `buoys/` | Buoy | 管理者の `%%DELETEBUOY` で削除可能。棋譜の復元対象外 |
| backup `snapshots/v1/` | CSA・meta・元 object version をまとめた JSON | 新しい key へ追加。`snapshots/` の indefinite bucket lock で上書き・削除を禁止 |
| backup `control/` | 進捗・lease・監視状態 | ETag 条件付き更新。lock の対象外 |

snapshot key は `snapshots/v1/YYYY/MM/DD/<id>/<meta-uploaded-ms>-<sha256>.json`。
日付は対局開始時刻の **UTC**、末尾は snapshot の内容に基づく SHA-256 である。
元の meta の版が変わると別 snapshot を保存し、以前の版も残す。
復元時の `games-index` は snapshot 内の同じ meta から再生成し、D1 にも upsert する。
R2 native versioning を前提にしていない。
v1 の `csa` は UTF-8 なら JSON 文字列、非 UTF-8 なら `{ "base64": "..." }` とする。
base64 は padding 付きの標準 alphabet に限定し、不正な padding・余分な文字・曖昧なフィールドを拒否する。
既存の文字列形式も読める。wdoor から取得した非 UTF-8 を含む本体は文字コード変換せず、
digest の検証・復元とも元の byte 列を使う。本体サイズの上限は base64 展開後にも適用する。

新しい export / import は meta に CSA の `csa_sha256` を保存する。コピー時はその照合と
元 object version の再確認を行い、取り込み途中の旧 meta と新 CSA の組を拒否する。
CSA は 2 MiB、meta は 64 KiB を上限とし、超過・欠損・不整合はエラーとして進捗を止める。
meta がまだ存在しない本体はバックアップ対象として数えない。終局 export の再試行を
復旧させてから再走査する必要がある。

古い native 棋譜は日付別と by-id の本体一致を確かめて保存する。これは native の
終局後の本体が不変であることを前提とする。古い外部棋譜 (`upload` / `wdoor`) は
`unverified_legacy` としてそのまま保全するが、自動復元を拒否する。元データと照合し、
通常の import の `force` で digest 付き meta に移行した後にバックアップし直す。
旧 snapshot は消さず、外部棋譜を含む復元では確認済みの版を選ぶ。

### 14.2 定期コピー・再試行・監視

既存の 15 分間隔 scheduled handler が `kifu-by-id/` を辞書順で走査する。
1 回最大 128 object、起動から 3 秒を過ぎると新しいコピーを開始しない。
進行中の R2 操作を 3 秒で打ち切る保証ではない。通知の待ち時間は最大 2 秒。
既存 backfill / rating / sweep と同じ起動時刻を用い、後続処理も共有の 25 秒枠を確認する。
処理件数と時間を監視し、継続的に遅れる場合は手動の `run` で追い付かせる。

コピー成功後に object ごとに checkpoint を保存する。エラーでは失敗した key の前で止まり、
次回同じ key を再試行する。snapshot の条件付き作成と内容一致確認により重複実行できる。
checkpoint の ETag と 60 秒 lease で同時実行を制限し、クラッシュ時は lease の期限後に再開する。
一周すると先頭から再走査し、古い日付で追加された棋譜や meta の修正も回収する。

元データの欠損・不整合でも自動 skip はしない。その key より後ろのコピーも停止するため、
`status` の `last_error` と `after_key` を確認し、次の `.meta.json` と対応する本体を調べる。

| 停止原因 | 回復操作 |
|---|---|
| native 本体が欠損し meta だけある | R2 権限・障害と GameRoom の export retry を復旧し、本体の書込み完了を確認する。retry が残っていなければ、保全した原本・DO 状態からの管理者による補修が必要 |
| legacy native の日付別と by-id が欠損・不一致 | 両方を保全して原本と照合し、採用する版を決めて欠損コピーを補修する。一致を確認できなければ停止したまま扱う |
| external の force import 中断による digest 不一致 | 取得元と対象 ID を確認し、同じ import を `force` 付きで最後まで再実行する。非 UTF-8 本文を UTF-8 に変換して合わせない |
| meta 不正、サイズ超過、出所を確認できない不整合 | 元 object を保全し、正しい metadata の補修または上限・復旧手順の見直しを管理者が判断する。本体の切詰めや削除で通さない |

補修後に `run --until-complete` を再実行すれば、保持された checkpoint から再試行する。
解消できない場合は未保護としてインシデントに残し、復旧担当へエスカレーションする。
`after_key` の書換えや meta の削除で問題の棋譜を飛ばして、走査完了扱いにはしない。

管理 API の `status` は `last_error`、`completed_at_ms`、`after_key`、`verified`、
`unverified_legacy`、`notification` を返す。件数は現在または直前の走査一周分で、全保存版の総数ではない。
構造化ログは `kifu_backup_progress` / `kifu_backup_failed` / `kifu_backup_notification_failed`。
`completed_at_ms` は全走査完了時刻であり、個々の棋譜の RPO を保証する値ではない。

任意の secret `KIFU_BACKUP_ALERT_URL` に HTTPS webhook を設定すると、コピー失敗・
24 時間超の走査遅延・未検証 legacy を `{ "text": "..." }` 形式で通知する。
通知先に管理 token や棋譜を送らず、redirect は追わない。checkpoint に種類別の最終試行時刻を保存し、
失敗・遅延はそれぞれ 1 時間に 1 回、未検証 legacy は 24 時間に 1 回に抑える。
legacy の通知直後でも新たな失敗・遅延を通知でき、同時に期限が来た種類は 1 回の webhook にまとめる。
1 実行の通知試行は最大 1 回で、通知後の checkpoint 保存に失敗しても、その実行では再送しない。
既存 checkpoint に種類別時刻がなければ未通知として読み込む。
checkpoint 自体を読み書きできない障害では永続的な抑制ができず、scheduled の発火ごとに通知し得る。
実行後の `notification` は、通知対象がなければ `idle`、通知先未設定なら `unconfigured`、最終送信の成功は
`delivered`、失敗は `failed`。送信失敗にも同じ間隔を適用し、各 `last_*_alert_ms` は成功時刻ではなく
試行時刻を表す。Worker/cron 全体の停止は通知できないため、外部監視で最終完了時刻も確認する。

運用目標は **RPO 24 時間、RTO 2 時間**。どちらも未計測の目標である。
有効化時に全件数・保存量・コピー一周時間・復元所要時間を測り、満たせるか判断する。
定期実行の件数上限だけでも 1 日 12,288 object、通常の本体と meta の 2 key/局では
最大 6,144 局/日である。時間枠や再試行により実際の能力はさらに下がる。
全件数がこの規模を超える場合、定期 cron 単独で全走査を 24 時間以内に完了できない。
有効化前に手動実行の運用を含めて評価し、必要なら頻度・処理予算や更新通知方式を見直す。
未検証 legacy、元データ不整合、meta のない未完 export は保護完了に含めない。

### 14.3 有効化と lifecycle

1. `infra/pulumi` の対象 stack で `kifuBackupEnabled: true` を設定し、preview で
   backup bucket / lock / lifecycle 以外の変更がないことを確認して apply する。
   bucket 名は production が `rshogi-csa-kifu-backup-prod`、staging が
   `rshogi-csa-kifu-backup-staging`。既定は false。
2. `snapshots/` に indefinite lock があり、`control/` は更新可能なことを API / Dashboard で確認する。
   作業用 sentinel で snapshot の上書き・削除が拒否されることを確かめる。
   保護された sentinel も保存対象に残るため、棋譜 key と区別できる名前にする。
   実 R2 binding で条件付き作成 (`etag_does_not_match: "*"`) が既存 key を上書きせず、
   checkpoint の ETag 条件付き更新が競合を拒否することも隔離した key で確認する。
3. 対象の `wrangler.<env>.toml` に `KIFU_BACKUP_BUCKET` を追加し、作成した bucket 名を指定する。
   通知先 secret を設定し、通常の deploy 手順を通す。
4. 下記 CLI で初回の全件コピーを完了し、エラー、未検証 legacy、元の件数との差異を確認する。
5. 隔離した復元先で単一棋譜と日付範囲を復元し、本体・meta・index・D1 の一致と所要時間を確認する。
   実 bucket の lock・通知・cron・復元まで確認して有効化完了とする。

Pulumi は bucket / lock / lifecycle を `protect: true` とし、lifecycle は
未完 multipart を 7 日後に abort する規則だけを持つ。snapshot の expiry は設けない。
primary 全体には lock を掛けない。export の再試行や meta repair、外部取り込みの更新を妨げるためである。
primary の棋譜本体・meta・`games-index` にも期限削除を設定しない。アプリ改修では棋譜本体を削除する経路を追加しない。
`force` が更新に伴って古い派生 index を整理することと、本体の削除は区別する。

expiry のない lifecycle だけでは API の削除・上書きを防げない。
[Bucket locks](https://developers.cloudflare.com/r2/buckets/bucket-locks/) は対象 object の
上書き・削除を防ぐが、権限を持つ管理者は lock 自体を変更できる。
[IaC の lifecycle](https://developers.cloudflare.com/r2/buckets/object-lifecycles/) と lock の drift を
運用監視し、変更権限を制限する。

旧版への rollback 前に、その版が現在の checkpoint と snapshot の形式を読めることを確認する。
未知の checkpoint フィールドや非 UTF-8 snapshot の base64 表現を読めない版へ戻す場合は、
`KIFU_BACKUP_BUCKET` の binding を外した構成でバックアップを停止し、bucket と `control/` を保全する。
対応する版で再開し、checkpoint の削除・書換えで旧版の読込みを通さない。

### 14.4 CLI と復元手順

repo root から Node.js 24 で `scripts/kifu-backup.mjs` を使う。
`ADMIN_API_TOKEN` は環境変数で与え、引数やログに書かない。
`--url` は対象 Worker の HTTPS origin。loopback のローカル検証のみ HTTP を許可する。
API は既存管理 token を要求し、Origin ヘッダー付きリクエストを拒否する。

```bash
node scripts/kifu-backup.mjs --help
node scripts/kifu-backup.mjs status --url https://<worker-host>
node scripts/kifu-backup.mjs run --url https://<worker-host> --until-complete --max-runs 100
node scripts/kifu-backup.mjs list --url https://<worker-host> --from 2026-10-01 --through 2026-10-02
node scripts/kifu-backup.mjs restore --url https://<worker-host> --snapshot '<snapshot-key>'
node scripts/kifu-backup.mjs restore --url https://<worker-host> --snapshot '<snapshot-key>' --apply
node scripts/kifu-backup.mjs restore --url https://<worker-host> --from 2026-10-01 --through 2026-10-02 --latest
```

| オプション | 既定 | 条件 |
|---|---|---|
| `--url` | 必須 | 資格情報・path・query のない Worker origin |
| `--from` / `--through` | through は from と同日 | list / 範囲 restore の UTC 開始日、両端を含む最大 3661 日 |
| `--game-id` | 絞り込みなし | 英数字・`-`・`_` の 1〜256 文字 |
| `--snapshot` | 範囲選択 | restore 専用。日付・game-id・latest と排他 |
| `--latest` | false | 日付・game ID ごとに元 meta の最新 upload 時刻を選ぶ。同時刻は拒否 |
| `--apply` | false | restore 専用。true のときだけ書き込む |
| `--until-complete` | false | run を走査一周完了まで繰り返す |
| `--max-runs` | 100 | run の繰り返し上限。1〜10,000 |
| `--help` | false | token なしでヘルプを表示 |

`run` は 1 リクエスト最大 128 object / コピー開始枠 20 秒、`--until-complete` は上限回数まで継続する。
エラー・busy・無効状態では終了コードを失敗にし、checkpoint は保持する。
`list` と日付範囲復元は 1 ページ 100 key で順次処理し、全件をメモリに載せない。
`--game-id <id>` で絞り込める。日付範囲は両端を含む UTC の対局開始日で、最大 3661 日。
`--game-id=` と `--snapshot=` のような明示的な空値は、未指定と区別して通信前に拒否する。

復元は既定で dry run。`--apply` で欠損 object だけを条件付き作成する。
各棋譜の全 target と D1 の同 ID 行を事前確認し、既存の異なる内容には 409 を返して上書きしない。
終了時刻が変わった同 ID の `games-index` が残る場合も、dry run・適用とも 409 で拒否する。
D1 が欠損していても orphan index を見落とさないよう、`games-index/` の列挙を最大 1,000 object
に制限して全体を確認する。続きがある場合と事前確認が 20 秒を超えた場合は、書込み前に 409 を返す。
進行中の I/O 自体を 20 秒で中断するものではない。D1 の読取り障害は 502 となり、書き込まない。
**1,000 object を超える既存索引がある bucket へは、この API では復元できない。** 大規模な既存
bucket の復旧には、同 ID の残存索引・D1 と復元版を照合する別の復旧手順が必要になる。
上限を超えた結果を「競合なし」と読み替えない。隔離先への復元でも索引数がこの上限を超えると停止する。
途中失敗では一部だけ作成され得るが、同じ snapshot の再実行で残りと D1 を補える。
**日付範囲全体はトランザクションではない**。後の棋譜で失敗しても先の復元は残る。
先に dry run の全結果を保存・確認し、対象への import / repair を停止してから適用する。
R2 の複数 object と D1 をまたぐ原子的な復元や、同時の force import との排他は提供しない。

同一日・同一 game ID に複数版があると、明示的な `--latest` または `--snapshot` を要求する。
`--latest` は元 meta の upload 時刻が最新の版を選び、同時刻の複数版は拒否する。
開始日が変更された ID は複数の日付に現れ得るため、`list` で確認し `--snapshot` を選ぶ。
通常の復元 API は異なる版を上書きしない。既存データの採否を決める作業は別途必要になる。

snapshot は CSA/meta/key の整合性を検証してから復元する。native 棋譜は日付別・by-id 本体、
meta、games-index の 4 object、外部棋譜は日付別を除く 3 object を戻す。
Buoy、進行中対局、Floodgate history、rating 集計、その他の D1 テーブルは対象外。
復元後は viewer 検索と棋譜取得を確認する。インシデント記録には対象環境・喪失範囲・日時、
採用した snapshot key と digest、dry run の結果、実施者、復元後の件数と整合性確認、未解決項目を残す。
管理 token や棋譜本文は記録に含めない。

backup だけを失った場合は primary を保全し、bucket / binding / lock を復旧した上で
`run --until-complete` により再同期する。途中の checkpoint が残っていれば、現在の一周を完了した後に
さらに一周を先頭から完走し、失われた key が checkpoint より前にあっても回収する。
現在の primary に残る版だけが再作成対象であり、失った旧版を現在の本体から再現することはできない。
残存する lock 済み snapshot は消さず、再同期後に件数・digest・復元を検証する。
primary と backup の両方が失われた場合、本機能だけでは復元できない。Cloudflare サポートへ
状況と保全済み情報を伝えてエスカレーションするが、サポート経由の復旧も保証されない。

### 14.5 費用と検証

保存量は「現在の棋譜数」ではなく **保持する snapshot 全版の JSON バイト数**で増える。
1 周に N 棋譜、P ページ、K 個の `kifu-by-id/` object がある場合、Class A は概ね
`P + K + 2 × 実行回数 + 新規 snapshot 数`（list・checkpoint・put）。
Class B は digest 付き棋譜で概ね `5N + 実行回数`（meta / CSA の get、各 head、snapshot get、checkpoint get）。
legacy native は日付別 get が加わり、再試行・管理操作・復元・通知も別途必要になる。
少数棋譜でも毎周走査するため、固定の「1 日数十操作」では見積もれない。

[R2 Standard 料金](https://developers.cloudflare.com/r2/pricing/) は保存 $0.015/GB-month、
Class A $4.50/百万操作、Class B $0.36/百万操作。アカウントの無料枠は
10 GB-month / A 100 万 / B 1,000 万操作で、他の利用と共有される。
実際の請求は料金ページ・丸め・使用量を確認する。転送量が無料でも操作と保存は有料になり得る。

ローカル検証は `kifu_backup` の Rust テストと `kifu_backup.test.ts` の Miniflare で行う。
Miniflare は隔離した R2 binding の copy / restore / 条件付き更新を試し、非 UTF-8 の wdoor
取り込みから元 byte 列の復元までを検証する。Cloudflare 側の bucket lock は fixture で上書き拒否を模擬する。
条件付き作成を含む実 R2 の動作や IaC の適用を証明するものではない。IaC policy テストも設定の意図だけを検査する。

```bash
cargo test -p rshogi-csa-server-workers
node --test scripts/kifu-backup.test.mjs
node --test infra/pulumi/kifu-backup-policy.test.mjs
cd crates/rshogi-csa-server-workers
pnpm install --frozen-lockfile
pnpm run build
MINIFLARE_SMOKE_SKIP_BUILD=1 pnpm run test:smoke kifu_backup.test.ts
```
