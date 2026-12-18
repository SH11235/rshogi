---
name: selfplay
description: "NNUE モデルの棋力評価と SPRT 検定。tournament ツールでエンジン間の総当たり対局、base-vs-N 対局、あるいは SPRT (逐次確率比検定) による有意差の早期判定を実行し、analyze_selfplay で集計・post-hoc 解析する。「評価して」「対局させて」「SPRT で検定して」「有意差を見て」「Elo 差を測って」等の棋力比較リクエストに使用する。"
user-invocable: true
---

# 自己対局評価スキル

以下の指示に従い、指定されたエンジン間の対局を実行し結果を集計する。
統計規範 (SPRT bounds・試行規律・採否判定) は本 SKILL の各節に記す。
規範から逸脱する場合は実験 doc に理由を事前登録する。
対応 OS は Linux / WSL2 (全手順) と Windows native (下記の各節で「Windows native」と明記した範囲)。
モードは主に 3 つ:

1. **総当たり (round-robin)** — 固定局数で全ペアを対局させて Elo 差・勝率を測る。デフォルト。
2. **base-vs-N** — 基準エンジン 1 体と challenger N 体だけを対局させる (`--base-label`)。総当たりの無駄を省く。
3. **SPRT (逐次確率比検定)** — A/B 2 エンジンで有意差を逐次判定し、境界到達で自動早期停止する (`--sprt`)。ユーザーが「SPRT」「逐次検定」「有意差」「早期停止」等を要求した場合はこちらを使う。

## 入力パラメータ

ユーザーから以下の情報を `$ARGUMENTS` として受け取る。
情報が不足している場合は質問して補完すること。

### 必須情報
- **対象エンジン一覧**: 各エンジンの commit ハッシュ（短縮可）、バイナリパス、説明
- **確認ポイント**: 特に注目する比較（例: "E vs D: TT 16bit の棋力効果"）

### デフォルト値（指定がなければ以下を使用）
- **開始局面**: `--startpos-file data/startpos/start_sfens_ply32.txt`（**必須**。平手からの対局は序盤の偏りで正確な棋力を測れないため、必ず開始局面集を使用すること。他の候補: `data/startpos/start_sfens_ply24.txt`, `data/startpos/taya36.sfen`。これらは local 専用 (gitignored `data/` 配下) で、他の contributor の環境には存在しないので skill 側で必要なら個別に配置する）。指定の startpos ファイルが存在しない (`test -s` が偽) 場合は、`--startpos-file` を外して平手で起動せず、ファイルの所在か代替の開始局面集を user に確認する
- time control: 下記 (b) の 3 択から比較軸で選ぶ
- スレッド: 1
- ハッシュ: 256MB
- 各方向の対局数: 100（双方向で200局/カード）
- NNUE: エンジンごとに `--engine-usi-option` で個別指定

### 対局条件の決め方

(a) 並列数と (c) SPRT 仮説・上限局数は **起動前にユーザー確認**する。推奨値とトレードオフを
示した上で尋ね、ユーザーが明示した値を使う。(b) time control は既定の 3 択から比較軸に合う
ものを選び、選んだ理由を起動前の提示に含める。どの項目も前回の run の値を**暗黙に踏襲しない**。

#### (a) 並列数 (`--concurrency`)

マシンの空き CPU は時々で異なり (学習・他ベンチが同時稼働していることが多い)、過剰
並列は時間制対局の実効 NPS/depth を下げて評価品質を落とす一方、過少だと無駄に時間が
かかる。確認時は「現在の CPU 負荷状況 (同時稼働中の学習/ベンチの有無とスレッド数)」を
添えて尋ねる。

Linux / WSL2 で rshogi engine を 1 本以上 `--engine` に渡す場合は、開始前に `df -h /dev/shm` で空き容量も
確認する。NNUE 共有重みの確保失敗は local heap へ無言でフォールバックし、片側だけの
fallback が A/B の偽差を生み得るため、満杯・僅少なら解消するまで起動しない。NNUE 共有重みは
Linux 専用の機構 (`crates/rshogi-core/src/nnue/shared_weights.rs`。他 OS では no-op) なので、
Windows native では `/dev/shm` 確認・wrapper・marker 検査はいずれも対象外。正常時の
engine stderr は `tournament` が内部 buffer に取り込むだけで永続化しないため、下記の
side 別 wrapper で rshogi の stderr を保存する。終了後の marker 確認は
「完了待ち・結果集計」の必須チェックに含める。

#### (b) time control: 既定の 3 択

| 選択肢 | flag | 使う場面 |
|---|---|---|
| **固定ノード 300k** | `--nodes 300000` | 同 FS 同 arch のモデル比較 (recipe / 量子化 / SPSA 差等)。NPS 差と CPU 競合の影響を排除して重み差だけを測る |
| **秒読み 1000ms (short time)** | `--byoyomi 1000` | search / 異 FS / 異 arch / 速度が変わる変更。実戦強度 = eval 品質 × NPS なので NPS 差を含めて測る |
| **フィッシャー 60s + 0.6s** | `--btime 60000 --binc 600` (後手も同値。`--wtime` / `--winc` で後手だけ変更可能) | 持ち時間配分 (時間管理) まで含めて測りたい比較。byoyomi (持ち時間 0) では engine が秒読みモードに入り毎手 byoyomi を使い切る (tournament も `MinimumThinkingTime=byoyomi` を注入) ので、時間管理の変更はフィッシャーでしか差が出ない。フィッシャーでは tournament が `RoundUpToFullSecond=false` を注入する (1 手 1 秒の下限と秒境界までの延長を外す) |

先後で異なる時計の例: `--btime 180000 --binc 2000 --wtime 600000 --winc 2000`
（先手 3 分 + 2 秒/手、後手 10 分 + 2 秒/手）。時計はエンジンでなく先後に固定される。
後手オプションは個別に省略可能で、省略時は対応する先手の値を使う。
後手オプションだけの指定や秒読みとの併用は不可。先後それぞれ持ち時間か加算時間の正値が必要。

- 異 FS で eval 品質と実戦強度を切り分けたいときは、固定ノードと時間制の両方を回す。
- 詳細な比較 (長時間 TC やマルチスレッド `--threads` > 1 が必要な評価。例: SMP・スレッド数に
  依存する探索変更) では、TC とスレッド数を既定 3 択によらず、並列数・局数と併せてユーザーと
  すり合わせて決める。

search / FS / arch / 速度が変わる対局を固定ノードでやると、本来実戦強度に効く NPS 差を
切り捨ててしまい、デプロイ実態と乖離する。
**「前回固定ノードだったから次も」と暗黙踏襲しない**。比較軸ごとに毎回選び直す。

#### (c) SPRT 仮説と上限局数

- 標準 bounds は用途別 2 種 (α=β=0.05):
  - **gainer (強くする変更)**: `--sprt-nelo0 0 --sprt-nelo1 10`
  - **simplification / non-regression**: `--sprt-nelo0 -10 --sprt-nelo1 0`
  - 負値はスペース区切りのまま渡せる。
- simplification の `<-10, 0>` は -5 nElo 級の退行を検出せず通し得る。簡略化 SPRT を
  乱発せず、保守性が必要なら期待局数を見積もり、より狭い bounds を事前登録する。
- **4 パラメータ (`--sprt-nelo0 / --sprt-nelo1 / --sprt-alpha / --sprt-beta`) は常に明示する**。
  CLI 既定値 (H0=0 / H1=+5) は規約標準と異なるため、省略すると別の検定が走る。
  標準以外の bounds を使う場合は実験 doc に理由を事前登録した上で。
- `--games`: 上限局数。**各方向の局数**であり、標準上限は `--games 5000` = 総 10,000 局。
  上限到達で境界未達なら inconclusive = **その patch は採用しない** (ただし accept_h0 と
  異なりアイデア族の終了ではない。再挑戦はコード・パラメータ・仮説・条件のどれをなぜ
  変えたかの事前記録が条件で、同一条件の引き直しや別 seed でのやり直しは不可)。上限延長は事前宣言
  した場合のみ、**到達前に** `control.json` の `target_games` で行う (到達後は延長不能)。
- **走行中の SPRT を途中停止しない** (LLR の途中値は停止理由にならない。例外は
  致命的実装不具合・設定誤り・game error の許容超過の 3 種のみ)。
- **試行規律のチェック**: 正式 SPRT は同一アイデア族で
  最大 3 回 / 同一 patch・同一条件の引き直し禁止 / `accept_h0` でそのアイデア族は終了 /
  全試行を実験 doc に記録 (採用 run だけ残さない)。
- **union patch (落ちたが正寄りだった変更の抱き合わせ再試験) の規律**: 最大 2 要素、
  数値調整級・密接な相互作用が説明できるものだけ (独立した概念の追加/削除は単独で通す) /
  `accept_h0` になった 2 案の結合救済は禁止 / union test も各要素のアイデア族の試行回数に
  算入する / 通っても寄与の切り分けが不明である旨を記録する。

#### (d) 開始局面選択の seed (`--seed`)

棋力評価では `--seed` の明示指定を必須とし、値を実験 doc の事前登録節に記録する
(再現性要件)。省略時に entropy 生成値が起動ログと `meta.json` に
出るのは、デバッグ等の非採用 run 向けの挙動であり、採否判定に使う run では
省略しない。独立 seed での再確認 (SPSA endpoint 等) では過去 run と異なる seed を
明示的に選ぶ。

#### (e) 実験 doc の事前登録

正式な棋力評価は、起動前に以下を実験 doc へ記録する: engine SHA、NNUE (ファイルと
FV_SCALE)、USI options、startpos ファイルと hash、seed、TC (nodes / byoyomi / btime+binc)、threads、
hash、SPRT bounds と上限局数。加えて実行機・backend・raw log の所在も記録する。

記録先は user の実験ノート (この repo には置かない)。user が置き場を指定していない場合は、
起動前の会話内の報告に同じ項目を書いて代える。最低限の書式:

```markdown
## 事前登録: {PURPOSE} ({run 名 YYYYMMDD-HHMMSS-PURPOSE})
- 目的 / 仮説: {確認ポイント。gainer / simplification の別}
- engines: {label}: {binary path} @ {SHA} ({edition}, {profile}) — 各 engine 1 行
- NNUE: {label}: {EvalFile} (FV_SCALE={値}) — 各 engine 1 行
- USI options: {共通 --usi-option と engine 個別 --engine-usi-option}
- startpos: {ファイル} (sha256={hash})
- seed: {SEED}
- TC: {--nodes N | --byoyomi MS | --btime MS --binc MS}、threads={N}、hash={MB}
- SPRT: nelo0={} nelo1={} alpha={} beta={}、上限 --games {N} (各方向) / 固定局数なら局数
- 実行機 / backend: {hostname 等} / {CPU backend 等}
- raw log: {$OUT の絶対パス}
- 規範からの逸脱と理由: {無ければ「なし」}
```

#### (f) startpos / engine USI option

これらはモデル / 評価目的に依存。startpos は `data/startpos/start_sfens_ply32.txt`
が default だが他にもある。USI option (FV_SCALE / LS_BUCKET_MODE / LS_PROGRESS_COEFF 等)
はモデルごとに必要なものが異なる。デフォルト 1 つに固執せず、対象モデルから判断 +
不明なら確認。

## 永続出力先 gate（起動前に必ず実行）

対局 JSONL は後で教師データに使う可能性があるため、出力先はユーザー相談で変える項目ではない。
**本体 checkout の絶対パス `rshogi/runs/selfplay/` に固定**し、linked worktree には出さない。

- 「本体 checkout」は branch 名では決めない。`main` branch 用でも `rshogi-main` 等は
  disposable worktree であり、保存先として禁止。
- `git worktree list --porcelain` の先頭 record（primary worktree）を canonical root とし、
  directory 名が厳密に `rshogi` かつ実在する通常 directory であることを確認する。
  条件を満たさなければ起動せず user に確認する。
- run 名は実在日時の `YYYYMMDD-HHMMSS-PURPOSE`。`YYYYMMDD_HHMMSS` や不正日時は禁止。
- `--out-dir` は必ず canonical root の直下
  `<canonical-rshogi>/runs/selfplay/YYYYMMDD-HHMMSS-PURPOSE` を絶対パスで渡し、起動前には
  run directory が存在しないことを確認する。
- Windows の junction / symlink、Linux の symlink を永続 root に使わない。
- engine の build は worktree でよいが、`xtask` が作る標準
  `engines/rshogi-usi-<edition>` を使う。`sprt-runtime-*` 等の独自 runtime directory を作らない。
- 同じ edition の 2 commit を比較する場合、`engines/rshogi-usi-<edition>` は同名で上書きされる。
  commit ごとの worktree で `xtask build` し、各 worktree の `engines/` (xtask は自分の
  workspace root 下に置く) の binary をそのまま `--engine` に渡す。起動前に各
  `<binary>.meta.toml` の `commit` が比較対象の commit と一致し、`commit_dirty = false` であることを照合する。
  下の stderr wrapper の例の `$PWD/engines/...` も、各 worktree の絶対パスに置き換える。
- 起動 script では build repo と log root を同じ変数に畳み込まない。log root は上記 canonical
  root からのみ組み立てる。

出力 directory を作る前に OS に合う bundled checker を通す:

```powershell
# Windows native
powershell -NoProfile -ExecutionPolicy Bypass `
  -File .claude/skills/selfplay/scripts/assert_output_root.ps1 `
  -Repo $PWD -OutDir $OUT
```

```bash
# Linux / WSL2
bash .claude/skills/selfplay/scripts/assert_output_root.sh "$PWD" "$OUT"
```

checker が失敗したら **起動禁止**。起動後に違反へ気付いても user 承認なしに job を kill しない。
状況を報告して指示を待つ。局数・並列数だけの変更は kill/restart せず `control.json` を使う。

## ビルドの注意 (pre-flight 必須 3 点)

engine build / feature 構成 / format 互換性の詳細は
[`edition-build` SKILL](../edition-build/SKILL.md) を参照。selfplay 起動前に
必ず以下を確認:

1. **同一 build profile** で全 engine を揃える (release / production 混在は NPS 比較に
   バイアス、`<binary>.meta.toml` で確認)
2. **NNUE format 互換性**: 使う ckpt の `nnue_ver` (例: `0x7af32f21` = 最新) を engine が
   読めること。`usi` → `isready` で `readyok` 確認、`Unknown NNUE version: 0x...` が
   出たら engine 再 build (`cargo run --release -p xtask -- build --edition <name>
   --profile production`)
3. **preset edition** 経由 (`xtask build`) が最も安全。手動 `cargo build` は feature
   漏れ / 過剰でバイアス源になる (過剰 feature は `readyok` 通過しても余分な accumulator
   field 残留で NPS に出る)

build trace は `engines/<binary>.meta.toml` に edition / profile / commit / built_at が
記録されるので、流用前に必ず確認。

## 実行手順

### 1. engine binary 準備

build / preset edition / feature 構成の詳細は
[`edition-build` SKILL](../edition-build/SKILL.md) を参照。selfplay 観点での最低要件:

- **モデル比較なら preset 経由で build**: `cargo run --release -p xtask -- build
  --edition <name> --profile production`。preset 一覧は `cargo xtask list-editions`
- 現行の既定ビルドでは遅延評価が有効で、`UseEvalHash` の既定は `false`。旧バイナリと
  EvalHash 無効でそろえる場合も `--usi-option UseEvalHash=false` を指定できる
- **既存 binary を流用するなら meta.toml で edition / profile / commit 確認**
  (明示した追加 feature は `features` 欄、実際のビルド feature は `--source-version` の
  `source-version` で確認)、ckpt format との整合が
  取れない (`Unknown NNUE version: 0x...`) なら rebuild
- **`usi` → `isready` で全 binary x 全 ckpt の load test を pre-flight**:
  ```bash
  echo -e "usi\nsetoption name EvalFile value {MODEL_PATH}\n{OTHER_OPTIONS}\nisready\nquit" \
    | timeout 30 {BINARY_PATH} 2>&1 | grep -E 'readyok|Error|Unknown NNUE version|panic'
  ```
  `readyok` 確認できれば selfplay 起動 OK

### 2. 出力ディレクトリの作成

上記 gate で検証した絶対パスだけを作成し、実験ごとのログ混入を防ぐ。

```bash
CANONICAL_RSHOGI=/absolute/path/to/rshogi
OUT="$CANONICAL_RSHOGI/runs/selfplay/$(date +%Y%m%d-%H%M%S)-{PURPOSE}"
mkdir -p "$CANONICAL_RSHOGI/runs/selfplay"
bash .claude/skills/selfplay/scripts/assert_output_root.sh "$PWD" "$OUT"
mkdir -p "$OUT"
```

- `{PURPOSE}` はユーザーの実験目的を短く要約したもの（例: `tt-16bit`, `lmr-tuning`）
- 検証済みの絶対パス `$OUT` を以降の `--out-dir` オプションで使用する
- 起動前の wrapper 準備は許容するが、既存の対局 JSONL / meta.json / control.json がある OUT は tournament が拒否する。再開・上書きは未対応。

#### Linux / WSL2: rshogi engine stderr の永続化

Linux / WSL2 で rshogi engine を 1 本以上 `--engine` に渡す run では常に、各 rshogi side の実 binary を `exec` する wrapper を
起動前に生成し、`tournament --engine` には実 binary でなく wrapper を渡す。wrapper は
process ごとに `$OUT/engine-stderr/<side>-<unique>.log` を作るので、正常終了した process の
共有重み marker も失われない。既存 process log が 1 件でもある `$OUT` では生成を拒否する。
その場合は旧 run を再利用せず、新しい run directory を作る。

```bash
WRAP=.claude/skills/selfplay/scripts/make_rshogi_wrapper.sh
BASE_ENGINE=$("$WRAP" "$OUT" base "$PWD/engines/rshogi-usi-{BASE_EDITION}") || exit 1
TEST_ENGINE=$("$WRAP" "$OUT" test "$PWD/engines/rshogi-usi-{TEST_EDITION}") || exit 1
```

side 名は `base` / `test` に限らず engine label と対応する一意な名前にする。YaneuraOu など
`nnue shared weights` marker を実装しない外部 engine は wrapper / marker 検査の対象外で、
そのまま実 binary を `--engine` に渡す。Windows native では wrapper を使わず、
`BASE_ENGINE=engines/rshogi-usi-{BASE_EDITION}.exe` のように xtask 成果物を直接指定する。

### 3. tournament バイナリで総当たり自己対局を実行

全エンジンに `--engine-label` を明示し、同一 run 内で重複しない短いラベルを付ける。
比較する差分に応じて選ぶ:

- NNUE 比較: モデルの basename（拡張子なし）を基本に、`step100000` / `step200000` など。
- 探索変更: `baseline` / `pass-root-bonus` など変更内容を表す名前。
- 設定比較: `threads1` / `threads8` など設定差を表す名前。

同名モデル・同名バイナリや wrapper を使う場合も、実験上の役割・変更名で区別する。
ファイル名でも読みやすい ASCII 英数字・`_`・`-` の48文字以内を推奨する。
`--base-label` / `--sprt-base-label` / `--sprt-test-label` は選んだ元ラベルに揃える。
実 binary のパス・SHA・NNUE・USI 設定は上記の実験 doc に記録し、ファイル名に詰め込まない。
tournament の meta には指定したコマンドパス・ラベル・USI 設定が保存されるが、wrapper 内の
実 binary や SHA は推定されない。出力名の整形規則は `crates/tools/docs/tournament.md` を参照する。

`tournament` バイナリ1コマンドで、全ペアの総当たり対局を並列実行する。
`--engine` を複数指定すると自動で C(N,2) ペアの対局を生成する。
Linux / WSL2 では、rshogi engine の `{ENGINE_A}` 等には上で生成した
side 別 wrapper のパスを指定する。

```
cargo run -p tools --release --bin tournament -- \
  --engine {ENGINE_A} --engine-label {SIDE_A} \
  --engine {ENGINE_B} --engine-label {SIDE_B} \
  [--engine {ENGINE_C} --engine-label {SIDE_C} ...] \
  --games {GAMES} {--nodes N | --byoyomi MS | --btime MS --binc MS} --hash-mb {HASH} --threads {THREADS} \
  --concurrency {CONCURRENCY} \
  --seed {SEED} \
  --startpos-file data/startpos/start_sfens_ply32.txt \
  --engine-usi-option "0:EvalFile={NNUE_A}" \
  --engine-usi-option "1:EvalFile={NNUE_B}" \
  --out-dir "$OUT"
```

- `--concurrency`: 並列対局数（デフォルト1）。CPUコア数に応じて調整。
- `--report-interval`: N局ごとに進捗を表示（デフォルト10）。
- `--engine-usi-option "INDEX:Name=Value"`: エンジン個別の USI オプション（0始まりインデックス）。
  デフォルトでは共通 `--usi-option` にマージされ、同じキーは engine 個別指定が上書きする。
  旧挙動の完全置換が必要な場合は `--strict-engine-usi-option` を併用する。
- **基準エンジンとの比較（1v1 含む）では `--base-label` を必ず付ける**。base-vs-N モードに
  なるだけでなく、meta 行に `base_label` が記録され、後から `analyze_selfplay --sprt` を
  ラベル指定なしで実行しても base/test の役割が自動推定される。`--engine` の指定順に
  役割の意味は無い（ファイル名・meta の label_black/white は指定順のまま）。
- `--base-label` は対局ペアを「基準を含むペアだけ」に絞る (`tournament.rs` の `base_idx`)。
  3 エンジン以上で基準を含む総当たりをしたいときは `--base-label` を付けず、基準のラベルは
  事前登録に書く。post-hoc では比較したいペアごとに、2 つのラベルと SPRT の 4 パラメータ
  (`--sprt-nelo0 / --sprt-nelo1 / --sprt-alpha / --sprt-beta`) をすべて明示する。meta に
  `base_label` も SPRT 情報も無いので、ラベルを省くと名前の推定に、パラメータを省くと
  既定値 (nelo0=0, nelo1=5) の別の検定に落ちる:
  ```
  cargo run -p tools --release --bin analyze_selfplay -- "$OUT"/*.jsonl --sprt \
    --sprt-base-label {BASE} --sprt-test-label {TEST} \
    --sprt-nelo0 0 --sprt-nelo1 10 --sprt-alpha 0.05 --sprt-beta 0.05   # 例は gainer の標準 bounds
  ```
- 出力は以下の2種類が `{out-dir}` に自動生成される:
  - `pair-{i}-{j}__{label_i}-vs-{label_j}.jsonl`（--engine 指定順の 0 始まり index + 整形した表示ラベル）: ペア別の棋譜ログ（各対局の指し手・評価値・結果）。例: `pair-0-1__baseline-vs-pass-root-bonus.jsonl`
  - `meta.json`: 対局設定・エンジン情報をまとめたファイル。対局条件の確認・再現に利用可能。

数局で終わる確認 run 以外 (SPRT・数百局以上の評価) はセッションから切り離して起動し、PID を残す
(Linux / WSL2。Windows native での切り離し起動・PID 監視の手順は未整備):

```bash
nohup setsid -w bash -c 'echo $$ > "$1/PID"; shift; exec "$@"' _ "$OUT" \
  cargo run -p tools --release --bin tournament -- ... --out-dir "$OUT" \
  > "$OUT/tournament.log" 2>&1 < /dev/null &
```

ジョブ自身が `PID` を書く (job control 下では `setsid` が fork するので `$!` は当てにならない)。

監視は `ps -p "$(cat "$OUT/PID")"` と `tournament.log` の mtime で行う。

#### 実行中の動的制御（再起動不要）

並列度や局数の変更は kill/restart せず `<out-dir>/control.json` を書き換える
(`{"target_games": N, "concurrency": M}`、どちらも任意。対局境界で反映)。
`target_games` の単位は CLI の `--games` と同じ「各方向あたり」で、2 エンジンなら合計の局数はその 2 倍
(進捗表示の分母も 2 倍で出る。合計 100 局で止めるなら 50)。
書き換えたら tournament の出力に `[control] applied: target_games=...` が出たことを確かめる。JSON として読めないと
`[control] ... のパースに失敗したため無視します` を出して前の値のまま続く (shell の引用符で崩れやすいので、ファイルを作ってから置く)。
`target_games` を減らしても発行済みペアのもう片側は完結する。セマンティクスの詳細は
`crates/tools/docs/tournament.md` の「実行中の目標局数変更と先後交換ペア」と
`crates/tools/src/bin/tournament.rs` 冒頭の doc コメントを参照する。
SPRT は起動時の `--sprt` でのみ有効化でき、途中トグルはできない。

#### 外部エンジンとの対局例

rshogi と YaneuraOu のように異なるエンジンを対局させる場合、
エンジンごとに必要な USI オプションが異なるため `--engine-usi-option` を使う:

```
cargo run -p tools --release --bin tournament -- \
  --engine "$BASE_ENGINE" --engine-label base \
  --engine /path/to/YaneuraOu-binary --engine-label test \
  --engine-usi-option "0:EvalFile=eval/halfkp_256x2-32-32_crelu/suisho5.bin" \
  --engine-usi-option "1:EvalDir=/path/to/eval" \
  --engine-usi-option "1:BookFile=no_book" \
  --games 100 {TC: (b) の 3 択から} --hash-mb 256 --threads 1 \
  --concurrency 5 --seed {SEED} \
  --startpos-file data/startpos/start_sfens_ply32.txt \
  --base-label base \
  --out-dir "$OUT"
```

### 4. 完了待ち・結果集計

`ps -p` で PID の終了を確認したら、`analyze_selfplay` ツールで対局ログを集計しサマリを生成する:

```
cargo run -p tools --release --bin analyze_selfplay -- "$OUT"/*.jsonl
```

`analyze_selfplay` は JSONL ファイルを読み込み、勝率・Elo差・手数分布などを集計して標準出力に表示する。
直接対決セクションでは trinomial Elo 差に加え、**pentanomial nElo（正規化 Elo）** を併記する。
nElo はペア単位 (同一開始局面・先後入替) で集計し、開始局面・先後の交絡を除去した
より正確な棋力差推定を提供する（SPRT の nelo と同じ指標）。

```
  A(engine-base) vs B(engine-test) | 2045局 | ... | Elo差:-36 ±15 | nElo:-37 ±15
```

この出力を元に、以下の内容をユーザーの private な実験ノートに記録する (この repo には置かない):

1. **対局条件**: time control (nodes / byoyomi / btime+binc)・スレッド・ハッシュ・対局数・NNUE
2. **総合結果表**: 各カードの勝敗・勝率・Elo差
3. **確認ポイントの評価**: ユーザーが指定した比較ポイントについての分析
4. **総括**: 全体的な傾向と推奨事項

採否判定の前に以下も確認する:

- **`max_moves` 到達率**: `analyze_selfplay` 出力の `max_moves 到達率` 行を見る。
  到達率 0.1% 未満は現状維持、0.1% 以上は長手数局を
  調査し、1% 以上は bounds の解釈より先に上限または千日手等のルール処理を見直す。
- **NNUE 共有重み** (Linux / WSL2 で rshogi engine を使う run): wrapper を使った各 rshogi
  side について、全 process log に `nnue shared weights [...]` の `shared` marker があり、
  `local` marker が無いことを確認する。missing / `local` が 1 件でもあれば結果を suspect
  扱いにし、原因を解消して再走する。marker 非対応の外部 engine は対象に含めない。

  ```bash
  CHECK=.claude/skills/selfplay/scripts/check_rshogi_shared_weights.sh
  "$CHECK" "$OUT" base || exit 1
  "$CHECK" "$OUT" test || exit 1
  ```

  外部 engine との例では rshogi 側だけ（例: `base`）を検査する。

### 5. SPRT モード（逐次確率比検定）

2 エンジン間で「有意差があるか」を早期判定したい場合は、`tournament --sprt`
を使う。境界に達した時点で新規チケット供給を停止し、進行中ゲームは完了待ちで
drain する。ライブで判定が走るので、従来の固定 `--games` より**大幅に時間を節約できる**
ケースが多い（一方で、差が微妙な場合は `--games` 上限まで走る）。

典型例 (gainer 標準): `base` エンジンと `test` エンジンで、H0=0 / H1=+10 nelo、
α=β=0.05、上限 `--games 5000` (総 10,000 局)。TC は上記 (b) の 3 択から比較軸で選ぶ。

```
cargo run -p tools --release --bin tournament -- \
  --engine "$BASE_ENGINE" --engine-label base \
  --engine "$TEST_ENGINE" --engine-label test \
  --games 5000 {--nodes N | --byoyomi MS | --btime MS --binc MS} --concurrency 8 \
  --startpos-file data/startpos/start_sfens_ply32.txt \
  --seed {SEED} \
  --base-label base \
  --sprt --sprt-base-label base --sprt-test-label test \
  --sprt-nelo0 0 --sprt-nelo1 10 --sprt-alpha 0.05 --sprt-beta 0.05 \
  --out-dir "$OUT"
```

simplification / non-regression の検定は `--sprt-nelo0 -10 --sprt-nelo1 0` に差し替える。

ポイント:

- **`--base-label`**: base-vs-N モード（基準エンジン 1 個固定）。`--engine` を複数指定しても
  base と他のエンジンのペアだけが対局対象になる。3 エンジン以上で総当たり不要なとき便利。
- **`--sprt-test-label` は必須**。SPRT は challenger 視点で集計されるため、どちらが
  H1 側（検定したい側）かを明示する。
- **`--games` は上限の保険**。SPRT が境界に達したら自動で止まるので十分大きく取ってよい。
- **`--concurrency`**: 並列対局でも pentanomial ペアリングは `pair_index` で一意化される
  ため、完了順が前後しても正しく集計される。
- ログファイルには `pair_index` / `pair_slot` が自動で書き込まれるので、後から
  `analyze_selfplay --sprt` で再判定できる。
- 走らせている最中に並列度を変えたい / `--games` 上限を増減したいときは、再起動せず
  `<out-dir>/control.json` で調整できる（上記「実行中の動的制御」を参照）。SPRT の
  途中有効化のみ未対応。上限延長は事前宣言した場合のみ。
- **run 終了時に error ペアの状況を確認する**: 最終サマリと `meta.json` の
  `error_pairs` / `retried_pairs` / `exhausted_pairs` を見る。規約は「error を含む
  論理ペアは丸ごと破棄し、**同一 startpos・同一先後割当で最大 2 回再対局**」。
  `exhausted_pairs > 0`
  (meta の `invalid: true`) の run は**統計を採用しない** (統計的敗北にも変換しない)。
  invalid は「再試行 2 回でも error が残った」という機械判定であり原因分類ではないので、
  ログから error の帰属を調査して分類に応じて扱う (インフラ起因 → 再試行、枯渇なら
  invalid のまま統計的敗北に変換しない / 原因不明 → invalid 寄りに倒し、成功局だけを
  選んで集計し直さない)。**candidate (または base) 起因の crash は SPRT 以前の品質
  gate 失敗**なので、run 中に気付いたら枯渇を待たず中断して調査する。
- **二段検定は例外運用**: 標準は単段。release-critical な変更や SPSA endpoint 等の
  選抜結果のみ、**独立 seed** (過去 run と異なる `--seed`) で同 bounds を再確認する。

境界到達時の出力例は `crates/tools/docs/tournament.md` の「SPRT 出力例」を参照する。

### 6. SPRT post-hoc 判定（完了済みログに対して再計算）

既に `tournament` で回し終わったログから SPRT 判定を再現・再検討したいときは
`analyze_selfplay --sprt` を使う。`pair_index` が書かれているログには
無損失で復元できる。**SPRT モードで起動していない通常 run のログでも使える**。

```
# SPRT モードで回した run: meta に記録された bounds で再現する (4 パラメータを渡さない)
cargo run -p tools --release --bin analyze_selfplay -- "$OUT"/*.jsonl --sprt

# meta に SPRT 情報が無い通常 run: 事前登録した bounds を 4 つとも明示する (例は gainer)
cargo run -p tools --release --bin analyze_selfplay -- \
  "$OUT"/*.jsonl --sprt \
  --sprt-nelo0 0 --sprt-nelo1 10 --sprt-alpha 0.05 --sprt-beta 0.05
```

数値パラメータは CLI → meta → 既定値の順で解決されるので、CLI で渡した値は meta の記録を
上書きする。SPRT run の再現で 4 パラメータを渡すときは、実行時と同じ値にする。

base/test のラベルは CLI 明示 → meta の SPRT 情報 → meta の `base_label` → ラベル名の順で
自動推定され、根拠が stderr に出る (詳細は `crates/tools/docs/tournament.md` の「SPRT post-hoc 判定」)。
推定された役割が逆だったらラベルを明示して再実行する。Wald パラメータの既定値
(nelo0=0, nelo1=5) は規約標準の bounds と異なるので、meta に SPRT 情報が無いログの
再判定では 4 パラメータを明示する。

通常の集計出力の末尾に SPRT レポートが追加される（`--json` 併用時は JSON 出力に
`sprt` フィールドが追加される）。

閾値を後から振り直して「どこで打ち切れたか」を検証するのにも使える (これは
診断・探索専用。採否判定は事前登録した bounds で行い、post-hoc の振り直しで
覆さない)。

## 入力例

```
/selfplay エンジン:
- base: {SHA} engines/rshogi-usi-{BASE_EDITION} ベースライン
- test: {SHA} engines/rshogi-usi-{TEST_EDITION} 評価したい変更

確認ポイント:
1. test vs base: 変更の棋力効果 (gainer SPRT)
```
