**日本語** | [English](build.en.md) | [简体中文](build.zh-CN.md) | [繁體中文](build.zh-TW.md)

# ビルドガイド

rshogi-usi バイナリの build 手順と、複数 NNUE architecture binary を運用するための
`cargo xtask` workflow をまとめる。
crates.io publish と engine release の公開手順は [RELEASING.md](../RELEASING.md) を参照。

## 目次

- [前提環境](#前提環境)
- [典型ワークフロー](#典型ワークフロー)
- [preset edition の選び方](#preset-edition-の選び方)
- [cargo xtask reference](#cargo-xtask-reference)
- [build manifest](#build-manifest)
- [xtask の WebAssembly target](#xtask-の-webassembly-target)
- [build profile の使い分け](#build-profile-の使い分け)
- [既存 build scripts との関係](#既存-build-scripts-との関係)

## 前提環境

- Rust toolchain (stable、`rust-toolchain.toml` の指定に従う)
- Linux / macOS / Windows。x86_64 の Windows / Linux では `.cargo/config.toml` の
  `target-cpu=native` により、ビルドした CPU に合う命令を使う。別のマシンへ配布する場合は
  実行先の CPU に合う設定でビルドする。並列探索に AVX2 は必須ではない。
- NNUE モデルは別途用意 (起動時 `setoption name EvalFile value <path>` で指定)
- **LayerStack (LS) 系 preset** (`edition-layerstacks*` および `edition-universal`) を動かす
  場合、モデルに合う bucket routing を明示する。`progresskpabs` モデルでは次を指定する:
  `setoption name LS_BUCKET_MODE value progresskpabs`、
  `setoption name LS_PROGRESS_BUCKETS value <学習時の bucket 数>`、
  `setoption name LS_PROGRESS_COEFF value <progress.bin path>`（bucket 数1では不要）。
  両玉の相対段で 9 bucket を選ぶモデルでは
  `setoption name LS_BUCKET_MODE value kingrank9` のみを指定し、
  `LS_PROGRESS_BUCKETS=0`、`LS_PROGRESS_COEFF` 未指定にする。
  `nnue-progress-diff` feature の有無によって routing 設定の要否は変わらない。HalfKX 単一 preset
  (`edition-halfkp-*` /
  `edition-halfka_hm_merged-*` 等) は LS 経路を通らないので不要。
  モデルは `$SHOGI_DATA/nnue/`、進行度係数は `$SHOGI_DATA/progress/` に用意する。
  `progresskpabsq16` を含む方式の違いと設定条件は
  [NNUE 対応表](./nnue-supported-architectures.md#振り分け方式の設定)を参照。

## 典型ワークフロー

### 開発・デバッグ build (1 binary)

```bash
# default は edition-universal (全 architecture runtime dispatch)
cargo build --release

# 単体テスト
cargo test
```

CI の `test` job は [cargo-nextest](https://nexte.st/) でテストを実行する (`ci-test` profile を使う)。手元でも
同じ runner で実行できる。doctest は nextest の対象外なので別に実行する。

```bash
cargo install cargo-nextest --locked
cargo nextest run --workspace
cargo test --workspace --doc
```

`cargo build --release` は `target/release/rshogi-usi`（Windows は `.exe`）を生成する。これは作業領域なので
別 preset を rebuild すると上書きされる点に注意。

### CI と依存関係の監査

`Rust CI` は pull request と、Rust ソース・Cargo 設定・`rust-toolchain.toml` などを
変更する `main` への push で検証する。`Security Audit` は `cargo audit --deny warnings`
で依存関係を検査し、毎日 03:17 UTC にも既定ブランチで単独実行する。定期監査は通常の
ビルド・テストと別の同時実行枠を使い、変更がない依存関係への新しい勧告も検出する。

tracked file の環境固有パス検査と、その正常系・失敗系のテストは次で実行できる。
Windows では native Git と同じ環境の Git Bash を使う。

```bash
bash scripts/check-tracked-abs-paths.sh
bash scripts/test-check-tracked-abs-paths.sh
```

検査対象は `check-tracked-abs-paths.sh` に定義したルートで、untracked file は含まない。
Git が起動できない、リポジトリを特定できない、index を読めない場合も非ゼロで終了する。

### 複数 architecture binary を残したい場合 (selfplay / SPRT / tournament)

`cargo xtask` を使うと preset ごとに別名で `engines/` 下に配置できる:

```bash
# 利用可能な preset を確認
cargo xtask list-editions

# 1 preset を build (engines/rshogi-usi-<preset> に配置)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt

# 複数 preset を順次 build (カンマ区切り or --edition 複数回)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-psqt,layerstacks-halfka_hm_merged-1536x15x32-threat
cargo xtask build --edition X --edition Y

# list-editions に表示される全 preset を build
cargo xtask build --all-presets

# Edition 軸と直交する opt-in feature を追加 (engines/rshogi-usi-<preset>+mimalloc に配置)
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --features mimalloc

# engines/ 配下の binary 一覧 + manifest を表表示
cargo xtask list-binaries
```

build 後、各 binary の横に `<binary>.meta.toml` が書き出される (commit hash / profile /
built_at / rustc 等を記録、後追い可能)。

## preset edition の選び方

preset edition は network architecture + LayerStack 構成 + activation を一意に決める
build target で、5 カテゴリ × 複数 concrete preset の構造を持つ。

| カテゴリ | 用途 | preset 名の例 | 含まれる arch |
|---|---|---|---|
| **universal** | アプリ / 開発、header 駆動の動的推論 | `edition-universal` | HalfKX / LS、全 5 FT、任意次元 |
| **HalfKX family** | 旧 NNUE 系統 (HalfKP / HalfKa\*) を dispatch | `edition-halfkx`, `edition-halfkx-any` | HalfKX 全 variant |
| **HalfKX specific** | HalfKX 単一 architecture 専用 | `edition-halfkp-crelu`, `edition-halfka_hm_merged-screlu` | 1 architecture 固定 |
| **LayerStack family** | LS 全 FT / size / ext を dispatch | `edition-layerstacks`, `edition-layerstacks-any-any-any` | ビルドに含む LS 構成 |
| **LayerStack specific** | LS 単一構成専用、tournament 用 | `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt` 等 | 1 構成固定 |

### どれを選ぶか (典型ケース)

| 状況 | 選ぶ preset | 理由 |
|---|---|---|
| `cargo build` で困っていない | `edition-universal` (= default) | 対応するモデルを実行時に構成 |
| 同じ NNUE モデルで SPRT / selfplay を回したい | specific preset (例 `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt`) | モデル構成に絞った専用ビルド |
| HalfKX 系モデル数本を切替えながら触りたい | `edition-halfkx-any` | activation 含む全 HalfKX を 1 binary でカバー |
| LS 系を size 違いで切替えたい | `edition-layerstacks-any-any-any` | size / ext を runtime dispatch |
| 全 arch / 任意 size をまとめて動作確認したい | `edition-universal` | header 駆動で対応 family を 1 binary に集約できる |

`edition-universal` の汎用実装は HalfKX と LayerStacks の寸法に合わせてバッファおよび dense layer を
動的に構成する。HalfKX は既知の payload サイズを優先し、未一致時は header の寸法を使う。
LayerStacks は header の寸法を使う。従って、新しい次元を
追加するたびに Cargo feature とバイナリを増やす必要はない。HalfKP / HalfKaSplit /
HalfKaMerged / HalfKaHmSplit / HalfKaHmMerged、HalfKX の CReLU / SCReLU /
PairwiseCReLU、LayerStacks の PSQT / Threat profile 0 / EffectBucket、および
KingRank9 / ProgressKPAbs / ProgressKPAbsQ16 bucket mode を扱う。
寸法の範囲や形式の制約は [NNUE 対応表](./nnue-supported-architectures.md)を参照。

静的 slot が併存する build では、対応する FT と寸法の拡張なし net を静的実装で読む。
PSQT・Threat・effect bucket・`ls_bucket=` 指定、prepacked、architecture override、
`nnue-progress-diff` 有効時は汎用実装を使う。rshogi-usi の読み込みログの
`NNUE LayerStack implementation=static|dynamic` で実装を確認できる。

一方、family / specific preset は従来どおり const-generic 実装を使う。大会、selfplay、
SPRT など同じモデルを長時間使う用途では、SIMD 最適化と dispatch 除去を得られる
specific preset を選ぶ。universal の目的はモデル互換性と配布サイズであり、固定
edition の置き換えではない。

### 命名規則

preset 名は `edition-{arch_class}-{slots...}` 形式:

- HalfKP: `edition-halfkp-{activation}`
- HalfKa\* (4 variant): `edition-{arch}-{activation}`
- LayerStack: `edition-layerstacks-{ft}-{size}-{ext}`
- HalfKX family alias: `edition-halfkx` / `edition-halfkx-any`
- LS family alias: `edition-layerstacks[-any-any-any]`
- universal: `edition-universal`

LayerStacks の `{size}` と Cargo feature `layerstacks-{size}` の中央の数は、shortcut を除いた
`fc_0` の活性化出力の数です。たとえば `2304x15x64` は `fc_0` に活性化出力 15 個と
shortcut 1 個を持ち、NNUE ヘッダーの `l2` は出力の合計である `16` です。

### slot 値の意味論

| slot 値 | 意味 |
|---|---|
| 具体値 (`1536x15x32`, `psqt`, `crelu`, `halfka_hm_merged` 等) | コンパイル時固定、その値以外はサポート外 |
| `none` (ext slot のみ) | 拡張なしを **明示** (省略との区別) |
| `any` | runtime dispatch、その軸の全候補を build に含める |

| slot 種別 | 具体値 | `none` | `any` |
|---|---|:---:|:---:|
| activation (HalfKX) | `crelu` / `screlu` / `pairwise` | ✗ | ✓ |
| ft (LS / HalfKX 共通) | `halfkp` / `halfka_split` / `halfka_merged` / `halfka_hm_split` / `halfka_hm_merged` | ✗ | ✓ |
| size (LS) | [対応する11構成](./nnue-supported-architectures.md#layerstacks)から選択 | ✗ | ✓ |
| ext (LS) | `psqt` / `threat` / `psqt_threat` / `threat256` / `threat512` / `threat768` / `threat_symdedup` / `threat512_symdedup` / `threat512_center_symdedup` / `threat512_compact_symdedup` / `threat512_compact_direct` | ✓ | ✓ |

- slot の省略は alias `edition-halfkx` / `edition-layerstacks` 以外では不可。全候補を
  dispatch したいときは `any` を書く。
- ext slot は列挙した拡張だけを ON、列挙しない拡張を OFF にする。複数拡張はアルファベット順に
  `_` で結合する (`psqt_threat`)。
- `threat256` は 1536x15x64 で256列の Threat を使う静的 edition。
- `threat512` は 1024x15x64 / 1536x15x32 / 1536x15x64 / 2304x15x64 で512列の Threat を使う静的 edition。
  `threat768` は 1024x15x64 / 1536x15x64 / 2304x15x64 で768列の Threat を使う。形式と変換は
  [`resize_nnue_threat`](../crates/tools/docs/resize_nnue_threat.md) を参照。
- `edition-halfkx` は `edition-halfkx-any`、`edition-layerstacks` は
  `edition-layerstacks-any-any-any` の短縮形。利用可能な preset は `cargo xtask list-editions` で確認する。
- slot 区切りは `-`、slot 内の複合語は `_` (tatara の `halfka-hm-merged` と同じ architecture を
  `halfka_hm_merged` と書く)。

## cargo xtask reference

### `cargo xtask build`

preset edition を build して `engines/` 下に配置する。

```
cargo xtask build [--edition <preset>[,<preset>...]] [--all-presets]
                  [--profile <name>] [--features <name>[,<name>...]] [--target <WASM target>]
```

- `--edition <name>` : preset edition (`edition-` 接頭辞省略可)。複数指定可
  (カンマ区切り or `--edition` 複数回)。
- `--target <target>` : `wasm32-wasip1` / `wasm32-unknown-unknown`。省略時は native。
  flags と配置名は [WASM target の手順](#xtask-の-webassembly-target)を参照。
- `--all-presets`    : `list-editions` の全 preset を順次 build。`--edition` と排他。
- `--profile <name>` : cargo profile。デフォルト `production` (LTO=fat、Full LTO、
  単一 codegen unit)。`release` は dev iteration 向け (thin LTO)、`profiling` は
  releaseの詳細debug情報付き、`production-profiling` はproductionの最適化条件に
  行情報を加えた解析用profile。`dev` はcargoのdefault debug build。
- `--features <name>` : edition に追加で有効化する rshogi-usi の opt-in feature。
  複数指定可 (カンマ区切り or `--features` 複数回)。build 対象の全 edition に付く
  (`--all-presets` とも併用可)。詳細は下の「追加 feature」参照。

build 後、`engines/rshogi-usi-<edition slug>` と `<binary>.meta.toml` がペアで
生成される。

#### 追加 feature (`--features`)

Edition とは独立したオプトインの feature (`mimalloc` / `prepacked-nnue` / `search-stats` /
`nnue-stats` / `tt-trace` / `diagnostics` / `allocation-stats` / `tt-write-stats` など) を preset edition に追加して build する。指定できる名前は
`crates/rshogi-usi/Cargo.toml` の `[features]` に定義されたもので、以下は受け付けない:

- rshogi-usi に存在しない名前
- `default` (xtask は `--no-default-features` で edition を 1 つに固定する)
- `edition-*` (edition は `--edition` で指定する)
- edition の構成部品: rshogi-core のいずれかの preset edition が bundle する feature
  (`mode-*` / `layerstack-arch` / `ft-*` / `layerstacks-<dims>` / `nnue-psqt` /
  `nnue-threat` / `nnue-effect-bucket` / `nnue-progress-diff` 等)。
  edition 名と実際の構成が食い違う binary を作らないため、該当 preset を `--edition` で選ぶ
- NNUE 構造の family: `threat-profile-*` / `threat-width-*` / `effect-bucket-*` で始まる名前は、preset に
  束ねられているかによらず family ごと拒否する (Threat 次元や EffectBucket の形を変える
  ため edition 経由でだけ選ぶ。preset の追加で受理される名前が変わることも防ぐ)

feature 同士の排他 (`mimalloc` と `allocation-stats` 等) は xtask では検査せず、
cargo build のエラーで検出される。

`use-lazy-evaluate` は TT hit 時の非 PV ノードで NNUE を再評価せず、TT の eval を再利用する。
置換表の衝突で別局面の eval を使うと探索木が変わるため、
無効時とは探索ノード数や指し手が変わることがある。Cargo の既定の build と `cargo xtask build` では有効になる。
xtask に従来どおり `--features use-lazy-evaluate` を指定することもできる。
Cargo で `--no-default-features` を使う場合は、edition とともに `use-lazy-evaluate` を明示すると有効になる。
TT の eval を再利用したノードでは EvalHash hit と同じく NNUE アキュムレータを更新せず、後で評価する子孫ノードが
計算済みの祖先から差分を適用するか refresh する。祖先をたどれる範囲が親だけの threat / HalfKX 系の net では
その分 refresh が増える。progresskpabs の bucket も、その子孫ノードで全駒から計算し直す。

#### SPSA の値を焼き込む

環境変数 `RSHOGI_EMBED_SPSA_PARAMS` に `.params` の絶対パスを渡して build すると、その値を探索の既定値として
実行ファイルに焼き込みます。`.params` を添えずに、調整した値で動く実行ファイルを配れます。

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset>
```

- 起動時に適用し、探索定数を固定値として扱います。
  調整用の `SPSA_*` / `SPSA_NET_*` は `usi` で広告しません (GUI の設定画面に出ず、GUI が既定値を送り返して
  焼き込んだ値を上書きすることもありません)。`setoption` で名前を指定すれば上書きでき、`engine_options.txt` で
  固定することもできます。`SPSAParamsFile` で指定したファイルや隣の `spsa.params` も、その上に重ねて読みます。
- rshogi の道具 (`spsa`・`tournament` など) は `usi` で広告したオプションにだけ `setoption` を送るので、焼き込んだ
  実行ファイルには `--usi-option SPSA_*=...` が届きません。`spsa` は、調整する定数が広告されていなければエラーで止まります。
  調整や定数を変えた対局には、焼き込まない build を使います。
- 値は build 時に数値に直して埋め込み、`.params` のテキストは実行ファイルに残しません。
- 起動時に `info string SPSA params embedded: N parameters (clamped: M)` を標準出力に出力します。M は範囲外のため範囲内に収めた値の数です。未知の名前を含む行については警告します。
  値の行が 1 つもないファイルを指定すると build が停止します。
- 焼き込んだ値は結果を変えるので、`rshogi-usi --source-version` の末尾に `+embedded-spsa-<内容の hash>` が付きます
  (git の作業木で build してソースの id が分かるときだけ。分からなければ他の feature と同じく `unknown` になります)。
- 相対パスは build script の作業ディレクトリ (crate の dir) からになり意図とずれるので、絶対パスだけを受け付けます。

#### 探索係数を固定して速くする (`fixed-search-params`)

SPSA の値を焼き込むときに `fixed-search-params` を付けると、探索中に読む係数がコンパイル時の定数になり、
同じ値なら探索の結果を変えずに速くなります。1 スレッドの NPS が約 3% 上がりました
(Ryzen 9 9955HX、AVX-512、PGO + BOLT の 1 つの構成での計測)。既定では無効です。

```bash
RSHOGI_EMBED_SPSA_PARAMS=/path/to/tuned.params cargo xtask build --edition <preset> --features fixed-search-params
```

- `RSHOGI_EMBED_SPSA_PARAMS` が必須で、指定が無ければ build が止まります。値の読み方は上の節と同じです。
- 係数は起動後に変えられません。`setoption`・`SPSAParamsFile`・隣の `spsa.params`・`engine_options.txt` で
  焼き込んだ値と違う値を指定すると、適用せずに `info string Warning: ... this build has fixed search parameters` を
  出力します。同じ値なら何も出しません。
- 調整 (SPSA) や、係数を変えた対局には使えません。`SPSA_NET_*` (評価関数の重みの補正) は今までどおり変えられます。
- `rshogi-usi --source-version` には、焼き込んだ値の hash とともに `fixed-search-params` が付きます。

#### エンジン名を変える

環境変数 `RSHOGI_ENGINE_NAME` を渡して build すると、`usi` に返すエンジン名 (`id name`) を変えられます。
指定が無ければ `RAMU` です。評価関数の大きさ違いの実行ファイルを同じ GUI に登録するときに区別できます。

```bash
RSHOGI_ENGINE_NAME="RAMU 2304" cargo xtask build --edition <preset>
```

- 前後の空白は取り除きます。改行などの制御文字を含む名前 (前後にあるものも) は build が止まります。
- 名前は UTF-8 のまま出すので、GUI によっては日本語などが文字化けします。ASCII の名前を勧めます。
- エンジン名は探索の結果を変えないので、`--source-version` には含めません。

#### 命名規則

- native: `engines/rshogi-usi-<edition slug>[+<feature>...][.exe]`
- WASM: `engines/rshogi-usi-<edition slug>[+<feature>...]--<target>.wasm`

- `<edition slug>` = preset edition から `edition-` 接頭辞を除いたもの
- `+<feature>` = `--features` で追加した feature。名前順にソートし重複を除いて並べるため、
  指定順によらず同じ構成は同じ名前になる。追加なしなら何も付かない。Edition 名は
  slot 区切りに `-`、slot 内の複合語に `_` を使い、feature 名も `-` を含むため、
  区切りにはどれとも衝突しない `+` を使う
- native build は Windows で `.exe` 拡張子を付与 (Linux/macOS は空)。WASM は host に関係なく `.wasm`

例:
```
edition=edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt

edition=edition-layerstacks-halfka_hm_merged-1536x15x32-none, features=search-stats,mimalloc
  → engines/rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-none+mimalloc+search-stats
```

### `cargo xtask list-editions`

rshogi-core の Cargo.toml から `edition-*` preset を抽出して列挙する。
新しい preset が追加された場合の発見にも使える。

```bash
$ cargo xtask list-editions
edition-halfka_hm_merged-screlu
edition-halfkp-crelu
edition-halfkx
edition-halfkx-any
edition-layerstacks
edition-layerstacks-any-any-any
edition-layerstacks-halfka_hm_merged-1536x15x32-none
edition-layerstacks-halfka_hm_merged-1536x15x32-psqt
...
edition-universal
```

### `cargo xtask list-binaries`

`engines/` 下の binary を manifest と合わせて整形表示する。以下の commit ID は例示用。

```bash
$ cargo xtask list-binaries
BINARY                                            EDITION                                        PROFILE     COMMIT    AGE  SIZE    STATUS
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt    edition-layerstacks-halfka_hm_merged-1536x15x32-psqt    production  0123abcd  2h   2.9 MB  current
rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-threat  edition-layerstacks-halfka_hm_merged-1536x15x32-threat  production  4567cdef  5d   2.8 MB  stale
```

STATUS 列:

| 値 | 意味 |
|---|---|
| `current` | manifest 記録の commit が HEAD と一致 |
| `stale`   | HEAD と異なる commit で build されている (古い) |
| `dirty`   | manifest 記録時に working tree が dirty だった |
| `(no manifest)` | xtask 経由 build でない binary (`.meta.toml` 不在、user が手動配置した場合) |
| `(manifest broken)` | `.meta.toml` が存在するが parse 失敗 (stderr に warning も出力) |

## build manifest

xtask 経由 build では `engines/<binary>.meta.toml` を同階層に書き出す。後から
「この binary はどの commit / profile か」を追跡するための manifest。

例 (commit ID は例示用):
```toml
schema_version = 1
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-psqt"
profile = "production"
commit = "0123abcd4567efab89abcdef0123456789abcdef"
commit_dirty = false
built_at = "2026-05-24T22:30:00+09:00"
rustc = "rustc 1.85.0 (abc 2026-01-01)"
binary = "rshogi-usi-layerstacks-halfka_hm_merged-1536x15x32-psqt"
```

`--features` 付きで build した場合だけ、`edition` の次に `features` が入る
(追加なしの build では field ごと省略され、上の例と同じ内容になる):

```toml
edition = "edition-layerstacks-halfka_hm_merged-1536x15x32-none"
features = ["mimalloc"]
```

`cargo xtask list-binaries` の EDITION 列も、追加 feature があれば binary 名と同じ
`<edition>+<feature>` 形式で表示する。

`--target` 指定時は `target = "wasm32-wasip1"` 等の field も記録します。
native build では省略し、旧 manifest は target なしとして読めます。

旧 v1 manifest (`flavor` field を含む) も `cargo xtask list-binaries` で
parse 失敗せず読める (serde 既定の未知フィールド silently ignore)。

| field | 内容 |
|---|---|
| `schema_version` | manifest schema version (現在 1) |
| `edition` | build に使った preset edition の正式名 |
| `features` | `--features` で追加した feature (ソート・重複除去済み)。追加なしなら field 自体を省略 |
| `profile` | cargo profile 名 |
| `commit` | `git rev-parse HEAD` の結果。取得失敗時は `"unknown"` + stderr warning |
| `commit_dirty` | build 時に `git status --porcelain` が非空だったか |
| `built_at` | build 完了時刻 (Local TZ、RFC3339) |
| `rustc` | `rustc --version` の出力。取得失敗時は `"unknown"` + stderr warning |
| `binary` | 同階層 binary のファイル名 |

manifest は selfplay/SPRT 後の事後検証 (「Elo +93 出た binary はどの commit?」「dirty
build じゃないか？」) で使う。

## build profile の使い分け

`Cargo.toml` で定義済みの profile:

| profile | 用途 | 設定 |
|---|---|---|
| `dev` (default) | デバッグ / 単体テスト | `opt-level=1`、`target/debug/` |
| `release` | 開発 iteration、軽い perf 比較 | `opt-level=3`、thin LTO、`target/release/` |
| `profiling` | perf 計測 (release + debug info) | release + debug info 保持 |
| `production` | 本番デプロイ / 公平 NPS 比較 | Full LTO、codegen_units=1、`panic=abort`、`target/production/` |
| `production-profiling` | production条件でのソース行対応付け | production継承、`debug="line-tables-only"`、`strip="none"` |

本番条件のホットスポットをソース行へ対応付ける場合は、例えば次のようにビルドする。

```bash
cargo run --release -p xtask -- build \
  --edition layerstacks-halfka_hm_merged-1536x15x32-none \
  --profile production-profiling
```

行情報だけを保持し、詳細な変数・型のデバッグ情報は目的としない。
Windows MSVCでは対応するPDBを `target/production-profiling/` に保持する。
xtaskが `engines/` へコピーするのは実行ファイルとmanifestのみで、PDBは含まれない。
再ビルドで上書きされる前に、解析対象の実行ファイルと対応するPDBを一緒に退避する。
バイナリを別の場所で解析するときも同じビルドのPDBを用意する。
debug情報によってコード配置が変わる可能性があるため、productionとバイナリや速度が
完全に同じとは限らない。速度のA/B比較では両側のprofileを揃え、解析用buildと混在させない。

xtask の `--profile` デフォルトは `production`。SPRT 等の棋力比較では profile を揃える。

PGO build は `scripts/build_pgo.sh` 参照 (NPS +6-7% を狙う、本番計測前の追い込み用)。

## 既存 build scripts との関係

- `scripts/build_pgo.sh`: profile-generate → benchmark → profile-use → build を集約。
  PGO build は xtask 統合 scope 外。直接 `bash scripts/build_pgo.sh --verify` を実行。
- `scripts/build_*.sh`: ad-hoc build script は readable な atomic feature 名
  (`layerstack-arch` / `layerstacks-*` / `nnue-psqt` / `nnue-threat`) を直接指定すれば動く。

`cargo build --features <atomic feature>` の直接指定もサポートするが、
新規 user は preset edition (`cargo xtask build --edition <name>`) 経由を推奨。

tools (`rescore_psv`・`gensfen` など、rshogi-core の NNUE の評価・探索を直接呼ぶツール) も
`--no-default-features` と atomic feature で 1 構成だけの build にできる。既定の build より速い。手順は
[rescore_psv の単一構成の build](../crates/tools/docs/rescore_psv.md#単一構成の-build) を参照。

## L2=64 の LayerStacks

`layerstacks-halfka_hm_merged-3072x15x64-none`、
`layerstacks-halfka_hm_merged-2304x15x64-none`、
`layerstacks-halfka_hm_merged-1536x15x64-none`、
`layerstacks-halfka_hm_merged-1024x15x64-none` は、L1 層の出力 16、L2 層の出力 64 (ヘッダーの `l2=16,l3=64`) の専用 edition。
FT 幅と L2 幅がモデルに一致する edition を選ぶ。
`edition-universal` はヘッダーから寸法を読み、L2=32 / 64 の両方を扱う。

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-3072x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-none --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1024x15x64-none --profile production
```

Threat 付きの net は、FT 幅とヘッダーの `ThreatWidth` に合う edition を選ぶ。
全幅の行には `ThreatWidth` 省略時と FT 幅を明記した場合が該当する。
この節で挙げる FT 幅 1536・2304・3072 の edition には `nnue-progress-diff` が含まれる。

| FT 幅 | Threat 幅 | edition |
|---:|---:|---|
| 1024 | 全幅 | `layerstacks-halfka_hm_merged-1024x15x64-threat` |
| 1024 | 512 | `layerstacks-halfka_hm_merged-1024x15x64-threat512` |
| 1024 | 768 | `layerstacks-halfka_hm_merged-1024x15x64-threat768` |
| 1536 | 全幅 | `layerstacks-halfka_hm_merged-1536x15x64-threat` |
| 1536 | 256 | `layerstacks-halfka_hm_merged-1536x15x64-threat256` |
| 1536 | 512 | `layerstacks-halfka_hm_merged-1536x15x64-threat512` |
| 1536 | 768 | `layerstacks-halfka_hm_merged-1536x15x64-threat768` |
| 2304 | 全幅 | `layerstacks-halfka_hm_merged-2304x15x64-threat` |
| 2304 | 512 | `layerstacks-halfka_hm_merged-2304x15x64-threat512` |
| 2304 | 768 | `layerstacks-halfka_hm_merged-2304x15x64-threat768` |

```sh
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-1536x15x64-threat512 --profile production
cargo run --release -p xtask -- build --edition layerstacks-halfka_hm_merged-2304x15x64-threat768 --profile production
```

AVX2 が有効で AVX-512 が無効な build では、L1 の出力が 16 の固定サイズは FT 出力の変換と L1 を融合し、
L1 より後ろの層も中間値をメモリに書き出さずに計算する。

それ以外の AVX2 以上の経路では、L2 層の出力 32 の専用経路は 32 幅の融合出力 kernel を使う。出力 64 は
活性化と出力層の内積を融合し、AVX512BW が有効なら64要素を一括処理する。VNNI があれば4項積和命令を使う。
それ以外の AVX2 環境では32要素ずつ処理し、最後に一度だけ水平加算する。評価ごとのヒープ確保は行わない。

## LayerStacks-DenseConcat

LayerStacks-DenseConcat は、`fc_0` の 16 出力すべてを活性化し、`fc_2` に 160 要素を渡します。

ヘッダーに `Head=DenseConcat,` があるモデルには、FT の種類・FT 幅・Threat 幅に合う固定 edition を使います。
HalfKaMerged の preset は、FT 幅 1024 / 1536・Threat 幅 512 のものだけです。ほかの preset はすべて HalfKaHmMerged 用です。

すべての構成に `nnue-progress-diff` が含まれます。

| Threat | 1024-16-64 の xtask preset | 1536-16-64 の xtask preset | 2304-16-64 の xtask preset |
|---|---|---|---|
| なし | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-none` |
| 全幅 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat` |
| 256 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat256` | — |
| 512 | `layerstacks-dense-concat-halfka_hm_merged-1024x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat512` |
| 768 | — | `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat768` | `layerstacks-dense-concat-halfka_hm_merged-2304x16x64-threat768` |

`PinnedPieces=1` がある full Threat モデルには、対応する静的 Threat edition と
`king-features` を指定します。1536×16×64、Threat 幅 512 の場合は
`--no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512,king-features` です。

FT 幅 768・Threat 部分幅 256 には `layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256` を使います。
`ThreatProfile=10` のモデルで局面ごとに再計算するには、静的 Threat edition に
`threat-refresh` を加えます。たとえば FT 幅 768・Threat 部分幅 256 なら
`cargo build --release -p rshogi-usi --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256,threat-refresh`
でビルドできます。この構成は、`Threat=96320` と、守りの印付きの `Threat=192640,ThreatDefended=1` を読み込めます。


FT 幅 4096 / 6144 / 8192 / 12288 の xtask preset は
`layerstacks-dense-concat-halfka_hm_merged-<FT幅>x16x64-<末尾>` です。

| FT 幅 | Threat なし | Threat 全幅 | Threat 部分幅 |
|---|---|---|---|
| 4096 | `none` | `threat` | — |
| 6144 | `none` | `threat` | `threat3072` |
| 8192 | `none` | `threat` | `threat2816` |
| 12288 | `none` | `threat` | — |

部分幅の Threat は、各視点で FT の前半と後半の先頭の列に、指定幅の半分ずつを加算します。
Threat と FT の合算は、AVX-512 VNNI を有効にした build と、AVX2 を有効にして AVX-512 を無効にした build では、FT 出力の変換と一緒に SIMD で行います。それ以外の build では、変換の前に要素ごとに足します。
探索の thread ごとの accumulator と cache は、12288 の全幅 Threat で約 28 MiB です。
12288 の駒 FT は展開後に最大約 1.8 GB、全幅の Threat は追加で約 2.66 GB の重み領域を使います。
12288 の全幅 Threat には 64-bit 環境が必要です。

```sh
cargo run --release -p xtask -- build --edition layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 --profile production
cargo build --release -p tools --bin eval_sfens --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072
cargo clippy -p rshogi-core --all-targets --no-default-features --features edition-layerstacks-dense-concat-halfka_hm_merged-6144x16x64-threat3072 -- -D warnings
```

Cargo の edition feature は preset 名に `edition-` を付けた名前です。
構成要素を直接指定する場合は、モデルの FT 幅に合う `layerstacks-dense-concat-<FT幅>x16x64`、`mode-specific`、`layerstack-arch`、およびモデルの FT に合う `ft-halfka_hm_merged` か `ft-halfka_merged` を有効にし、既定の feature を無効にします。
Threat 付きのモデルには `nnue-threat` を追加し、部分幅のモデルにはさらに対応する `threat-width-*` を追加します。
構成要素の直接指定は rshogi-core を build する場合向けです。tools と rshogi-usi は crate ごとに feature の受け渡しが異なるため、上記の edition feature で build します。
4096 / 6144 / 8192 / 12288 の内部次元 feature `layerstacks-<FT幅>x15x64` は DenseConcat 専用です。
`threat-width-3072` は 6144、`threat-width-2816` は 8192 の固定 DenseConcat edition 専用で、他の部分幅 feature とは排他的です。

ヘッダーに `PSQT=` があるモデルは、FT 幅と Threat 幅に合う edition に
`nnue-psqt` を足して build します (例: `cargo build --release -p rshogi-usi --no-default-features
--features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-none,rshogi-core/nnue-psqt`)。
EffectBucket と `prepacked-nnue` との組み合わせは build 時に拒否します。

### FT 幅 1024 / 1536 と Threat 512

xtask preset は `layerstacks-dense-concat-<FT>-<FT幅>x16x64-<末尾>` です。モデルの FT と ThreatProfile の ID に合う末尾を選びます。

| 末尾 | ThreatProfile の ID | Threat の次元数 | `halfka_hm_merged` | `halfka_merged` |
|---|---|---|---|---|
| `threat512` | 0 | 216,720 | ✓ | — |
| `threat512_symdedup` | 4 | 216,720 | ✓ | — |
| `threat512_center_symdedup` | 5 | 216,720 | ✓ | — |
| `threat512_compact_symdedup` | 6 | 198,288 | ✓ | ✓ |
| `threat512_compact_direct` | 7 | 198,288 | ✓ | ✓ |

次元数が同じでも、ID が違うモデルの重みは使い回せません。ID 6 は玉の位置に応じて Threat のマスを左右反転し、ID 7 は反転しません。

CPU 命令はビルド時に決まります。次の例では、実行先の CPU に合う方だけを実行します。同じ edition の出力先は共通なので、両方残す場合は先にできた方の名前を変えます。

```bash
ed=layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512_compact_direct
# AVX2
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo xtask build --edition "$ed" --profile production
# AVX-512 VNNI
RUSTFLAGS="-C target-cpu=x86-64-v4 -C target-feature=+avx512vnni" cargo xtask build --edition "$ed" --profile production
```

## xtask の WebAssembly target

`--target wasm32-wasip1` または `--target wasm32-unknown-unknown` を指定できます。
省略時は従来の native build です。対象 target を `rustup target add <target>` で事前に追加してください。

```sh
cargo xtask build --edition universal --target wasm32-wasip1 --profile dev
cargo xtask build --edition layerstacks-halfka_hm_merged-1536x15x32-none --target wasm32-unknown-unknown
```

成果物は `target/<target>/<profile>/rshogi-usi.wasm`（dev は debug）から
`engines/rshogi-usi-<edition>[+features]--<target>.wasm` に配置します。
`CARGO_TARGET_DIR` を指定した場合はその配下です。相対指定は workspace root 基準です。
manifest の optional `target` と `list-binaries` の EDITION 列でも target を確認できます。
従来の native 配置名と旧 manifest の読み込みは変わりません。

WASM build では非空の `RUSTFLAGS`、`CARGO_ENCODED_RUSTFLAGS`、`CARGO_BUILD_RUSTFLAGS` を拒否します。
host の `target-cpu=native` などが混入しないよう、それらを unset し、WASM 用の指定は
`CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS` または `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS` に移してください。
空の global flags は build 子プロセスから除き、target 専用 flags は変更せず Cargo に渡します。
この検査は環境変数だけが対象です。ユーザー側の Cargo config にある `build.rustflags` 等は検査しません。
SIMD128 は target 専用 flags の `-C target-feature=+simd128` / `-C target-feature=-simd128` で切り替えます。
Relaxed SIMD 対応環境で NNUE の 7bit 入力向け内積を使うには、
target 専用 flags に `-C target-feature=+simd128,+relaxed-simd` を指定してください。
命令を含むモジュールは非対応環境でロードできないため、両方に配信するときは
通常の SIMD128 版も別名で保存し、ロード前に対応状況を確認してください。
同じ edition・追加 features・target の成果物は SIMD flags が違っても上書きされます。
manifest は rustflags の完全な記録を持ちません。

`--features wasm-threads` は WASM target でのみ指定できます。これは core の threaded 経路を有効化する
build オプションであり、WASI 上の並列探索や browser の thread pool 初期化を提供しません。
`wasm32-unknown-unknown` 成果物も browser へそのまま組み込める保証はなく、実行環境側の組込みが別途必要です。
WASI での `MaterialLevel=1` の起動確認には `scripts/run_wasi.mjs` を利用できます。

## fixed edition の WebAssembly ビルド

WASI では `node scripts/check_fixed_wasm.mjs` で、5 FT の fixed
`1536x15x32-none` edition を SIMD128 on/off の 10 構成で検証できます。
スクリプトは `cargo build -p rshogi-usi --target wasm32-wasip1 --no-default-features`
に edition feature を渡して実際にリンクし、各成果物に USI startup smoke を実行します。
xtask を経由しません。準備・単一 FT の再検証・target directory は
[scripts の手順](../scripts/README.md#fixed-edition-の-wasi-起動検証)を参照してください。

この smoke は Material 評価での `usi` / `isready` までを対象とします。
NNUE loader・forward・探索の正当性、および browser 向けの組込み互換性は別の検証が必要です。

## 今後の追加予定 (本ドキュメントの未対応項目)

別 Issue で追加予定:

- `cargo xtask verify <binary>`: 既存 binary に USI smoke (usi/isready/readyok) を流す
  自動検証。preset → 推奨 NNUE model のマッピング policy 決定後に着手 (Tier 2)。
- `cargo xtask clean --stale`: 古い binary を listing / 削除 (destructive、user 確認 prompt 付き)。
- preset → model 対応表 / SPSA tune 後 binary の運用 doc。

## 関連 ドキュメント

- [`engines/README.md`](../engines/README.md) (binary 保管方針)
- [`docs/nnue-supported-architectures.md`](./nnue-supported-architectures.md) (NNUE arch 一覧)
- [`docs/nnue-architecture-detection.md`](./nnue-architecture-detection.md) (auto-detect ロジック)
