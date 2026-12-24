---
name: edition-build
description: "rshogi engine の preset edition build と NNUE format 互換性管理。xtask で多数の architecture variant (HalfKP / HalfKA / HalfKA_HM、LayerStack 1536x15x32 / 3072x15x64 等の build サイズ名 (網羅は `cargo xtask list-editions`)、PSQT / Threat / progress-diff) を build し engines/ 配下に配置する。古い engine binary が新 NNUE ckpt format (`Unknown NNUE version: 0x...`) を load できない場合の rebuild 手順、preset から外れた手動 cargo build 時の feature 表、build profile (release / production) 選択基準を扱う。「engine build」「edition build」「format 互換性」「Unknown NNUE version」「preset 一覧」等のリクエストに使用する。"
user-invocable: true
---

# rshogi engine build / edition 管理スキル

rshogi は HalfKP / HalfKA / HalfKA_HM (split / merged) などの feature-set、LayerStack
1536x15x32 / 3072x15x64 などの build サイズ名 (§5 の 3)、PSQT / Threat 等の拡張、を
組み合わせた多数の architecture variant をサポートする。これらは Cargo feature の組合せで
build し、preset として `xtask` から呼び出せる。

本 SKILL は engine binary の build と NNUE format 互換性管理を扱う。
selfplay / SPRT 等の対局運用は [`selfplay` SKILL](../selfplay/SKILL.md) を参照。

## 1. preset edition の取得

利用可能な preset 一覧は xtask から取る (skill に一覧を写さない):

```bash
cargo run --release -p xtask -- list-editions
```

名前は `edition-<arch 系>-<feature-set>-<サイズ>-<拡張>` の形で、既定推奨は
`edition-layerstacks-halfka_hm_merged-1536x15x32-none`。`edition-layerstacks-any-any-any` は
動的 dispatch 全部入り (計測用)、`edition-halfkp-crelu` 等の非 LayerStack は旧系統。
サイズ名の中央の数は `fc_0` の活性化出力の数で、shortcut 1 個を除く。たとえば `1536x15x32` の
`fc_0` の総出力数は 16 で、NNUE ヘッダーの `l2` も 16。

## 2. xtask build (推奨経路)

preset 名 (`edition-` 接頭辞省略可、複数指定可) を指定:

```bash
# 単一 edition
cargo run --release -p xtask -- build --edition layerstacks-halfkp-1536x15x32-none --profile production

# 複数 edition (順次 build)
cargo run --release -p xtask -- build \
  --edition layerstacks-halfkp-1536x15x32-none \
  --edition layerstacks-halfka_hm_merged-1536x15x32-none \
  --profile production

# 全 preset
cargo run --release -p xtask -- build --all-presets --profile production

# Edition 軸と直交する opt-in feature (mimalloc / search-stats 等) を追加
cargo run --release -p xtask -- build \
  --edition layerstacks-halfka_hm_merged-1536x15x32-none \
  --features mimalloc --profile production
```

出力:

- `engines/rshogi-usi-<edition>` (binary)
- `engines/rshogi-usi-<edition>.meta.toml` (build trace: edition / profile / commit / built_at / rustc)

`--features <name>[,<name>...]` を付けた場合は binary 名が
`rshogi-usi-<edition>+<feature>[+<feature>...]` (feature は名前順) になり、meta.toml に
`features = [...]` が記録される。追加なしの build とは別ファイルになるので上書きしない。
指定できるのは rshogi-usi の `[features]` にある opt-in feature だけで、`default` /
`edition-*` / edition の構成部品 (`layerstack-arch` / `nnue-psqt` / `nnue-progress-diff`
等、preset が bundle する feature) / NNUE 構造の family (`threat-profile-*` /
`effect-bucket-*`、preset に束ねられていない member も含む) は拒否される。
詳細は `docs/build.md`。

`engines/` は gitignored なので長期保持される (`target/production/` は `cargo clean`
で消える、`/tmp/` は再起動で揮発するため使わない)。

## 3. build profile

NPS 比較を含む評価では **全 engine 同一 profile** で揃える:

| profile | LTO | codegen-units | overflow-checks | 用途 |
|---|---|---|---|---|
| `release` (cargo の既定。xtask `--profile` の既定は `production`) | thin | 4 | true | 開発・短時間検証 |
| `production` | fat | 1 | false | **配布・SPRT・性能計測** (推奨) |

production は release より約 1.5% 低い instructions/node を達成する。異 profile を混在
すると evaluator/search に無関係な NPS 差が生まれ、評価結果がバイアスを受ける。

古い binary を流用する場合は **必ず profile 確認** (`<binary>.meta.toml` の `profile`
フィールド)。不明なら再 build。

## 4. NNUE format 互換性 (pre-flight 必須)

新しい NNUE ckpt format (例: `num_buckets` explicit version = `0x7af32f21`、新 quant
flag を使った export) は古い engine binary で **load 失敗 → fatal panic** する:

```
info string Error loading NNUE file: Unknown NNUE version: 0x7af32f21.
            Expected 0x7af32f16 (HalfKP) or 0x7af32f20 (HalfKaHmMerged^)
thread 'main' panicked: EvalFile was explicitly set but failed to load.
```

selfplay / SPRT 起動前に以下 3 段の pre-flight check を踏むこと。

### (a) ckpt の version と arch 確認

先頭 4 byte (little-endian) が format version、その後に arch 文字列が続く:

```bash
od -An -tx4 -N4 <ckpt.bin>
# 7af32f21 ← num_buckets explicit、最新 engine 必要
# 7af32f20 ← num_buckets implicit (=9)、旧 engine 互換
head -c 512 <ckpt.bin> | strings -n 8 | head -2   # Features=... の arch 文字列
```

version 定数の正典は `crates/rshogi-core/src/nnue/constants.rs`。

### (b) engine binary の build commit 確認

```bash
ls -la engines/<binary>
cat engines/<binary>.meta.toml
# edition / profile / commit / built_at が記録されている (features は edition 名から逆引き)
git show <meta.toml の commit>:crates/rshogi-core/src/nnue/constants.rs | grep -i '<(a) の version>'
```

ckpt は rshogi 外の trainer で作られるため、ckpt 側から rshogi commit は観測できない。
build commit の `constants.rs` に (a) の version 定数が無ければ rebuild 必要。有っても
feature-set / dim / 拡張の対応は (c) の load test で判定する。

### (c) 試金石: usi-isready で load test

```bash
echo -e 'usi
setoption name EvalFile value <ckpt.bin>
setoption name FV_SCALE value <net の FV_SCALE>
<bucket mode ごとの setoption (下表)>
isready
quit' | timeout 30 engines/<binary> 2>&1 | grep -E 'readyok|Error|Unknown NNUE version|panic'
```

| net | 追加する setoption |
|---|---|
| LayerStacks + progresskpabs (tatara の f32 係数) | `LS_BUCKET_MODE value progresskpabs` / `LS_PROGRESS_BUCKETS value <学習時の routing bucket 数>` / `LS_PROGRESS_COEFF value <progress.bin>` |
| LayerStacks + progresskpabsq16 (`f64` LE の係数ファイルを読み込み Q16 に量子化して進行度を計算する。YaneuraOu / BulletOu SFNN で使う形式) | `LS_BUCKET_MODE value progresskpabsq16` / `LS_PROGRESS_BUCKETS` / `LS_PROGRESS_COEFF` をモデルの設定に合わせて。`progresskpabs` で代用しない (同じ係数ファイルを読めて `isready` も通るが、量子化境界で別の bucket を選ぶ。`crates/tools/docs/nnue-routing.md`) |
| LayerStacks + kingrank9 (格納 bucket 数 9 の net) | `LS_BUCKET_MODE value kingrank9` のみ。`LS_PROGRESS_BUCKETS` / `LS_PROGRESS_COEFF` は付けると `isready` で拒否される |
| 非 LayerStacks (`halfkp-crelu` 等の HalfKP / HalfKA) | なし (`EvalFile` と `FV_SCALE` だけ) |

LayerStacks で `LS_BUCKET_MODE` を省くと既定が無いので `isready` で失敗する。
`FV_SCALE` は (a) の arch 文字列に `fv_scale=N` があればその N で、`FV_SCALE` を 0 (既定) の
ままにすると自動でその値を使う。arch 文字列に無い net は、モデル作成時に記録した値を明示する。

`readyok` 確認できれば OK。`Unknown NNUE version: 0x...` 等の error が出たら `xtask
build` で再構築。

## 5. Cargo feature の構造 (preset から外れた実験的組合せ用)

通常は preset で十分なので xtask 推奨。preset で対応できない実験的組合せのみ手動 build。

feature は 5 カテゴリの組み合わせ:

1. **feature-set** (どれか 1 つ): `ft-halfkp` / `ft-halfka_split` / `ft-halfka_merged`
   / `ft-halfka_hm_split` / `ft-halfka_hm_merged`
2. **architecture 経路** (LayerStack は必須): `layerstack-arch` (LayerStack network
   経路を含める。単一 arch の mode-specific build では HalfKP/HalfKA dispatch が外れ
   `evaluate_dispatch` を直接呼ぶ)
3. **LayerStacks のサイズ feature** (どれか 1 つ): `layerstacks-1536x15x32` / `layerstacks-1536x31x32`
   / `layerstacks-768x15x32` / `layerstacks-768x7x32` / `layerstacks-512x15x32`
   / `layerstacks-1024x15x32` / `layerstacks-3072x15x32` / `layerstacks-2304x15x64`
   / `layerstacks-3072x15x64` / `layerstacks-1536x15x64` / `layerstacks-1024x15x64` (rshogi-core `Cargo.toml` の
   「LayerStack network L1 サイズ slot」が正典)。複数同時指定は cycles +5.5% 退行
4. **拡張 / 最適化**: PSQT や Threat を使うモデルに合わせて `nnue-psqt` / `nnue-threat` を指定する。
   部分幅の Threat (`threat-width-*`) には幅ごとのサイズ制限があり、`mode-specific` と `layerstack-arch` が要る
   (`nnue-runtime-dimensions` とは併用できない)。
   `mode-*` を指定する build では、`nnue-progress-diff` には `mode-specific` と
   `1536x15x32` / `1536x31x32` / `3072x15x32` / `2304x15x64` / `3072x15x64` /
   `1536x15x64` のいずれかが必要 (`crates/rshogi-core/build/checks.rs`)。
5. **Threat profile** (Threat 使用時に任意で 1 つ): `threat-profile-same-class` (id1) /
   `threat-profile-same-class-major-pawn` (id2) / `threat-profile-step-attacker` (id3) /
   `threat-profile-full-symdedup` (id4、dims は full と同一) /
   `threat-profile-center-symdedup` (id5、dims は full と同一) / `threat-profile-compact-symdedup` (id6) /
   `threat-profile-compact-direct` (id7、dims は id6 と同一) / `threat-profile-cross-side` (id10)。
   除外 pair で次元を削減した変種で、未指定は full (id0)。edition grammar に profile 軸は
   無いが、需要のある profile は ext 値に複合語として畳んだ concrete preset を整備する
   (例: `layerstacks-halfka_hm_merged-1024x15x32-threat_same_class` /
   `…-threat_same_class_major_pawn` / `…-threat_step_attacker` /
   `layerstacks-halfka_hm_merged-1536x15x32-threat_symdedup` /
   `layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512_compact_direct`)。preset が無い profile は `nnue-threat` に
   `threat-profile-*` を手動で 1 つ足す。engine と学習 net の profile は
   一致必須 (不一致は EvalFile load 時に dims mismatch で reject)。

最新 feature 名は実コード確認 (preset だけなら `cargo xtask list-editions`):

```bash
sed -n '/^\[features\]/,/^\[lib\]/p' crates/rshogi-core/Cargo.toml | grep -E '^[a-z][a-z0-9_-]* *='
```

### モデル → feature 対応表

preset 名から逆引きできる。preset と等価な features は下表、または rshogi-core
Cargo.toml の `edition-*` feature 定義で確認する (meta.toml の `features` は `--features` の追加分だけで、
edition を構成する feature は載らない)。下表は代表例で、全 preset は `cargo xtask list-editions` で見る。手動 build 列は `--no-default-features --features` に渡す値で、
preset がある構成は edition feature をそのまま使う (rshogi-usi の default は `edition-universal`)。

| アーキ | preset 名 (`xtask build --edition`) | 手動 build features (`--no-default-features --features …`) |
|---|---|---|
| LayerStack 1536x15x32 | `layerstacks-halfka_hm_merged-1536x15x32-none` | `edition-layerstacks-halfka_hm_merged-1536x15x32-none` |
| 同上 + PSQT | `layerstacks-halfka_hm_merged-1536x15x32-psqt` | `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt` |
| 同上 + Threat | `layerstacks-halfka_hm_merged-1536x15x32-threat` | `edition-layerstacks-halfka_hm_merged-1536x15x32-threat` |
| 同上 + PSQT + Threat | `layerstacks-halfka_hm_merged-1536x15x32-psqt_threat` | `edition-layerstacks-halfka_hm_merged-1536x15x32-psqt_threat` |
| 同上 + Threat (cross-side, id10) | (preset 無し、profile 軸は手動) | `edition-layerstacks-halfka_hm_merged-1536x15x32-threat,threat-profile-cross-side` |
| LayerStack 1536x31x32 | `layerstacks-halfka_hm_merged-1536x31x32-none` | `edition-layerstacks-halfka_hm_merged-1536x31x32-none` |
| LayerStack 768x15x32 | `layerstacks-halfka_hm_merged-768x15x32-none` | `edition-layerstacks-halfka_hm_merged-768x15x32-none` |
| LayerStack 768x7x32 | `layerstacks-halfka_hm_merged-768x7x32-none` | `edition-layerstacks-halfka_hm_merged-768x7x32-none` |
| LayerStack 512x15x32 | `layerstacks-halfka_hm_merged-512x15x32-none` | `edition-layerstacks-halfka_hm_merged-512x15x32-none` |
| LayerStack 1024x15x32 | `layerstacks-halfka_hm_merged-1024x15x32-none` | `edition-layerstacks-halfka_hm_merged-1024x15x32-none` |
| LayerStack 1536x15x32 + HalfKP | `layerstacks-halfkp-1536x15x32-none` | `edition-layerstacks-halfkp-1536x15x32-none` |
| 非 LayerStack 旧 (CReLU/SCReLU) | `halfkp-crelu` / `halfka_hm_merged-screlu` 等 | preset 推奨 |

### 手動 cargo build (preset 外実験)

```bash
cargo build --profile production -p rshogi-usi \
  --no-default-features \
  --features mode-specific,layerstack-arch,ft-halfka_hm_merged,layerstacks-768x15x32
# binary を engines/ にコピーして退避
cp target/production/rshogi-usi engines/rshogi-usi-custom-768x15x32-<purpose>
```

注意:

- rshogi-usi / rshogi-core の default feature は `edition-universal` (header 駆動の runtime
  次元)。固定構成を build するときは必ず `--no-default-features` で外し、edition feature か
  atomic feature (`mode-specific` + arch + ft + サイズ + 拡張) を明示する
- 探索経路の有限パス権 (pass_rights の評価 / PASS NMP) は既定で無効。使う build だけ
  `search-pass-rules` を明示する。旧 `search-no-pass-rules` は何もしない互換用で、指定は不要
- 過去の `layerstacks-1536` (L1/L2 区別なし) feature は廃止済
- `cargo build` は同一 profile・同一 crate で feature が異なっても同じ出力パスに書き出す。
  別 feature 構成を残したい場合は **build 直後に別名 cp** 必須 (xtask は自動でやる)
- 過剰 feature は `readyok` を通過してしまい evaluator に余分な accumulator field 残留
  で NPS バイアスになる。**build cmd 自体の grep 検査が唯一の検出手段** (preset 経由なら
  meta.toml の edition 名から構成を特定可)

## 5b. 新しい大きさ・edition を足したとき (評価の前に必須)

LayerStack の新しい固定サイズや edition を足したら、対局評価に入る前に、既存の近い固定サイズ
(`1536x15x64` など) にある最適化が新しい構成でも有効かを確かめる。

- 洗い出す: L1 の融合カーネル (`ls_l1_kernel.rs` の対応条件)、build の組み合わせ検査で大きさごとに
  許している feature (`build/checks.rs`、`nnue-progress-diff` 等)、prepacked・融合用の重みの生成、
  静的・汎用併載の振り分け表。乗せられないものは理由を PR 本文に書く。
- 測る: AVX-512 機 (本番と同じ CPU 系統) で、既存の大きさと NPS を比べる (1 thread・CPU 固定・
  同じ局面で交互に回す。計測の作法は [`usi-perf-measure` SKILL](../usi-perf-measure/SKILL.md))。
  FT が小さいのに既存より遅いなど、想定と逆なら評価に進まず実装を疑う。
- 理由: 汎用経路のまま時間制の対局を回すと、実装の遅さを net の性質と取り違え、その評価は意味を失う。
  固定 nodes の対局は速さに依らないが、時間制のカードと NPS の比較は無駄になる。

## 6. troubleshooting

| 症状 | 原因 | 対処 |
|---|---|---|
| `Unknown NNUE version: 0x7af32f21. Expected 0x7af32f16 / 0x7af32f20` | engine が旧 format しか対応していない (rshogi 側 format 拡張前の build) | `xtask build --edition <name> --profile production` で最新再 build |
| `EvalFile was explicitly set but failed to load` | 上記 format mismatch、もしくは ckpt path 間違い、ckpt の feature-set/dim と engine の build が不一致 | (1) §4 (a) の arch 文字列を確認、(2) engine の preset/features を arch に合わせる |
| `readyok` 通過するが evaluator 出力おかしい | 過剰 feature で余分な accumulator field 残留 / 必要 feature 不足 | preset 経由で build し直し、対応表で feature 確認 |
| NPS 差が説明できない | binary 群が release / production 混在 | 全 binary を同一 profile で rebuild |
| 小さい大きさの net の方が遅い | 新しい大きさが既存の最適化経路 (融合カーネル等) に乗っていない | §5b で洗い出して実装を直す |

## 7. 関連 SKILL

- 対局運用 (selfplay / SPRT): [`selfplay` SKILL](../selfplay/SKILL.md)
- NNUE 検証 / 数値同等性: [`verify-nnue` SKILL](../verify-nnue/SKILL.md)
