# spsa — 調整の開始から再開・採用までの手順

rshogi の探索定数を初期値から調整し、得られた値を独立した対局で確かめます。個々の引数は [spsa のオプション](spsa.md#オプション)、調整対象は [探索パラメータの一覧](spsa-internals.md) で確認できます。

`tune/README.md` や `spsa` のメッセージに旧節番号がある場合は、次の対応表から参照してください。

| 旧節番号 | 現在の参照先 |
|---|---|
| §3 | [第4節 組数と並列数を決める](#4-組数と並列数を決める) |
| §4.1・§10.7 | [第13節 同期実行の再開と旧結果の再利用](#13-同期実行を再開する) |
| §10 | [第8節 YaneuraOu と rshogi の間で値を移す](#8-yaneuraou-と-rshogi-の間で値を移す) |
| §10.6（§10.6.0〜§10.6.3） | [第9節 YaneuraOu を調整する](#9-yaneuraou-を調整する) |

## クイックスタート

リポジトリのルートで Bash を使います。`SHOGI_DATA` を共有データのルートに設定し、`base.bin` と `openings.txt` を手元の評価関数と開始局面集に合わせてください。まずは 100 組（200 局）で動作を確かめます。

```bash
cargo build --release -p rshogi-usi
cargo build --release -p tools --bin generate_spsa_params --bin spsa --bin spsa_stats_to_plot_csv
mkdir -p spsa_params
RUN_DIR="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_lmr"
./target/release/generate_spsa_params --output spsa_params/canonical.params
args=(
  --run-dir "$RUN_DIR" --init-from spsa_params/canonical.params
  --engine-path ./target/release/rshogi-usi --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin"
  --startpos-file openings.txt --require-startpos-file
  --active-only-regex '^SPSA_LMR_' --seed 1
  --total-pairs 100 --batch-pairs 8 --concurrency 4
  --threads 1 --hash-mb 256 --byoyomi 1000 --max-moves 320 --timeout-margin-ms 1000
)
./target/release/spsa "${args[@]}"
```

- 生成先は上書きされます。既存の起点を使うなら生成を省きます。エンジンの隣から `engine_options.txt` を外し、定数を焼き込んでいないビルドを使います。Windows では実行ファイルに `.exe` を付けます。
- 起動直後の `active params` と初期値を確認し、`stats.csv` の更新量と `values.csv` の値を追います。初回は早期停止を使わず、最後まで動かします。
- 中断後は同じシェルで `./target/release/spsa "${args[@]}" --resume` とします。別のシェルなら作業先と引数を復元してください。起点を再生成したり日時を取り直したりしません。

## オプション

この手順で最初に決める項目です。ほかの指定と制約は [全オプション](spsa.md#オプション) を参照してください。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--dispatch MODE` | `batch` | まとめて更新する `batch`、または [組ごとに更新する async](#非同期で更新する) |
| `--run-dir DIR` | — | 実行ごとに新しい保存先を指定。`--worker-stdio` 以外は必須 |
| `--init-from PATH` | — | 調整の起点。`--use-existing-state-as-init` と排他 |
| `--startpos-file PATH` | — | 戦型の偏りを抑えるための局面集 |
| `--total-pairs N` | — | 総組数（1 以上）。通常は必須。旧指定と排他 |
| `--batch-pairs B` | — | batch 専用。1 回に更新する組数（1 以上、省略時 8） |
| `--concurrency N` | `1` | 同時に指す局数（async では組数、1 以上） |
| `--seed N` | — | 乱数の種。batch では再開時にも同じ値を指定 |

## 1. 起点を選ぶ

`--init-from` には [generate_spsa_params](generate_spsa_params.md) で生成した既定値、調整済みの値、手で調整した値を使えます。探索の既定値、USI の宣言値、生成される値は共通です。既存ファイルは自動更新されないので、比較に使ったファイルとエンジンの版を保存し、別名で再生成した値と比べます。

YaneuraOu の `tune.py` 由来のファイル（水匠の `suisho*.params` など）は、[列の意味](#7-params-ファイルの形式と移行) を確認してから、[そのままの名前で調整](#9-yaneuraou-を調整する) するか、[rshogi の名前に変換](#8-yaneuraou-と-rshogi-の間で値を移す) します。

## 2. 開始局面と終局条件を決める

`--startpos-file` には USI の局面を 1 行に 1 つ書きます。SFEN だけでも使えます。空行と `#` で始まる行は読み飛ばします。

```text
startpos moves 2g2f 8c8d 6i7h 8d8e 2f2e 4a3b 3i3h 7a7b
startpos moves 2g2f 8c8d 2f2e 8d8e 7g7f 4a3b 8h7g 3c3d
sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1 moves 7g7f
```

- 同じ局面で先後を入れ替えた 2 局を 1 組にし、局面の選び方と先後の有利不利によるばらつきを抑えます。特定の戦型に偏らないよう、[やねうら王の互角局面集](https://github.com/yaneurao/YaneuraOu/releases/tag/BalancedPositions2025) や tournament の自己対局・floodgate 棋譜の先頭 N 手を使います。
- 局面を指定しないと平手初期局面に固定されます。本番では `--require-startpos-file` で指定漏れを防ぎます。単一局面での確認には `--sfen "<sfen>" --random-startpos false` を使えます。
- 開始手順を適用した局面を起点に、毎手 `position sfen ... moves ...` でその局の全手順を送ります。履歴は毎局・再試行時にリセットします。置換表の保持とは独立して、探索で反復を利用できます。[対局履歴](tournament.md#エンジンに渡す対局履歴) を送らない実行とは作業先を分け、対局ツールのコミットを記録します。
- 開始局面を含め同一局面が 4 回現れると千日手です。通常は引き分け、連続王手は王手を掛けた側の反則負けとして数えます。評価値による投了・勝ち・引き分けの個別裁定はありません。async では [両側の評価の一致による裁定](#175-両側の評価の一致による裁定---adjudicate-agreement) だけを使えます。

## 3. 時間制御を選ぶ

| 目的 | 指定例 | 注意 |
|---|---|---|
| 通常の調整 | `--byoyomi 1000` | 目安は 100〜1000 ミリ秒。短すぎると時間を使い切れず、結果がばらつく。NPS が安定する長さを選ぶ |
| 時間管理も調整 | `--btime 30000 --binc 1000` | Fischer で持ち時間 30 秒、加算 1 秒。async では [機械の速さに合わせて補正](#17-fischer-と-nps-による時計の補正---nps-scaling) できる |
| CPU の速度差を避けて探索量を固定 | `--nodes 1000000` | 複数スレッドでも合計値。1 手の期限は `--nodes-timeout-ms` |

Fischer ではその手に残り時間と加算の合計まで使えます。指した後の残り時間は「残り時間 + 加算 − 消費時間」（下限 0）で、加算より少なくなることもあります。通常は総手数の上限 320 手、時間切れ判定の猶予 1000 ミリ秒から試します。

`NetworkDelay`・`NetworkDelay2` は 0、`MinimumThinkingTime` は秒読みならその時間、Fischer とノード数固定なら 0 です。`--usi-option` で明示した値を優先します。

## 4. 組数と並列数を決める

- 試運転は 100〜500 組、本番は対象数の 50〜500 倍が出発点です。小規模な枝刈りの調整なら 5,000〜10,000 組、全体なら 30,000 組以上が目安です。組数を増やすと収束を見極めやすくなりますが、対局時間もほぼ比例して増えます。
- batch では 4〜32 組の範囲で、まず 8〜32 組を試します。B 組をまとめると同じ向きで 2B 局指して 1 回更新し、完了組数が B 進みます。大きくするとばらつきが減る一方で更新頻度が下がります。
- たとえば LMR・Futility・Null Move Pruning など 30 項目以内なら `--total-pairs 5000 --batch-pairs 16` で 10,000 局、313 バッチです。まとめて試す例は `--active-only-regex '^SPSA_(LMR|FUTILITY|NMP)_' --total-pairs 6400 --batch-pairs 32 --concurrency 8` です。
- 並列数は物理コア数を `--threads` で割った値を目安にします。batch 方式では実行開始時または再開時に `min(並列数, 2 × min(B, その時点の残り組数))` 個の worker を作り、全バッチで再利用します。残り 0 ならエンジンを起動しません。各 worker は plus と minus の 2 本を再利用するので、両方の置換表と評価関数のメモリを見込みます。

2B を超える枠を使うには B を増やすか、seed と保存先を変えて別々に実行します。64 物理コアで 16 並列ずつ 4 回分を同時に動かす例です。CPU の割り当てが重ならないよう、必要に応じて各プロセスの cpuset を分けてください。

```bash
# 例: 64 物理コアで 4 run を並列実行 (各 16 worker, batch_pairs=8)
for s in 1 2 3 4; do
  ./target/release/spsa --run-dir "runs/spsa/$(date -u +%Y%m%d_%H%M%S)_seed${s}" \
       --init-from spsa_params/canonical.params \
       --total-pairs 5000 --batch-pairs 8 \
       --concurrency 16 --seed $s \
       --startpos-file openings.txt \
       --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin" \
       --threads 1 --hash-mb 256 --byoyomi 1000 &
done
wait
```

`runs/spsa/*seed*/stats.csv` を pandas や awk で結合して比較します。

## 5. NUMA マシンで CPU を割り当てる

2 ソケットなど複数の NUMA ノードがある機械では、探索スレッドがノードをまたぐと NPS が落ちたり局ごとの差が広がったりします。Linux の既定は `--cpu-affinity numa` です。たとえば `--threads 8 --concurrency 48 --cpu-affinity numa` とします。

- `/proc/self/status` の許可 CPU と `/sys/devices/system/node/node*/cpulist` を使い、各 worker に同じノードの論理 CPU を `--threads` 個ずつ割り当てます。ノードは順に巡回し、メモリ専用ノードは除きます。手番側だけが探索するため、同じ worker の 2 本は同じ CPU を使います。
- コンテナの cpuset 内に必要な組を作れない、許可 CPU のあるノードが無い、構成が非公開で読めない場合は起動エラーです。構成を公開するか、クラウドの割り当て制限、意図的な過剰割り当て、比較診断などで OS に任せるときは `--cpu-affinity off` を指定します。Linux 以外の既定は `off` です。
- 起動ログの論理 CPU 番号を貸出条件や `lscpu -e=CPU,NODE,SOCKET,CORE` と一緒に保存します。共有 NNUE 重みの物理ページは移動せず、別ノードへのアクセスが残ることがあります。ノード別の NPS とばらつきを確認してください。

## 6. 調整対象を絞る

一度に動かす項目が多いほど勾配の推定がばらつきます。まず 10〜20 項目ずつ、[グループと正規表現](spsa-internals.md#グループ別に選ぶ) から選びます。

1. 探索木への影響が大きい LMR・Futility・Null Move Pruning を調整します。
2. 評価補正と履歴テーブルの初期値を調整します。
3. 手ごとの枝刈り（Step 14）、Aspiration Window、置換表による打ち切りを調整します。

グループごとに結果を次の起点にします。`--active-only-regex` に一致しない有効な項目は保存値を変えず、両側・全バッチに同じ値を送ります。整数は最近接整数（同距離なら 0 から遠い側）に丸めて範囲に収め、実数は範囲内の現在値を使います。対局の設定が同名の初期 USI オプションに優先します。過去の段階的な調整で対象外の保存値と実際の既定値や明示値が異なる可能性があれば、元の成果物を残し、バイナリ・オプション・比較基準を確認して影響する比較だけを再評価します。

SPSA 実行中に除外するには 7 列目の後、`//` の前に `[[NOT USED]]` を置きます。対応表を使うときの未対応項目と同様に、送信・摂動・更新から外れます。マーカー付きの行も出力ファイルに残ります。

```text
# spsa-format: c-end-r-end-v1
SPSA_CORR_PCV_WEIGHT,int,9536,0,32768,1638,0.002
SPSA_LMR_TABLE_COEFF,int,2809,1024,8192,358,0.002 [[NOT USED]] //base=2809
```

## 7. `.params` ファイルの形式と移行

[入力形式](spsa.md#入力形式) のとおり、`name,type,value,min,max,c_end,r_end` の行より前に `# spsa-format: c-end-r-end-v1` を 1 回だけ置きます。`generate_spsa_params` と、`--base` を省いた `yo_to_rshogi_params` の既定値は共通です。

| 列 | 意味 | 算出式 |
|---|---|---|
| 列6 `c_end` | 終端の摂動幅 | `max(1, round((max - min) / 20))` |
| 列7 `r_end` | 終端の学習率係数 | `0.002` |

| 入力 | 使い方 |
|---|---|
| 上記 2 ツールと `generate_net_spsa_params` の出力 | 宣言付きで `--init-from` に渡す |
| 宣言の無い v4 の起点や `state.params` | 列 6・7 が確認済みなら `--assume-c-end-r-end` を使う。`yo_to_rshogi_params --base` でも指定可能 |
| 古い変換結果、`tune.py` 由来、追跡外の `tune/*.params`・`spsa_params/*.params` | 名前の体系と列の意味を別々に確認する |
| `step,delta` 形式 | 列 6 が `max(1,round(range/200))`、列 7 が `range/20` など。新しいファイルに同名の値だけ移し、範囲と列 6・7 を設計し直す |

古い学習率を保つ自動変換はありません。YaneuraOu 名なら `yo_to_rshogi_params` で古い `--base` を省くと値だけを移せます。条件を変えたら別の作業先で始めます。逆変換は YaneuraOu 側の列を保持するため形式宣言を付けません。

未宣言の状態からの再開は [既存ファイルの利用](spsa.md#既存ファイルの利用) に従います。手で宣言を足すと SHA-256 が合いません。未宣言の起点を再び渡す間は確認フラグも必要です。

### 摂動幅と学習率を決める

- `c_end` は摂動幅の終端目標です。[初期幅](spsa-internals.md#更新の計算) は `c_end × 総組数^γ` なので、`c_end > 0`、`γ > 0`、総組数が 2 以上のときに終端目標より大きくなります。`r_end` は学習率の係数で、更新量は勝敗和や摂動幅にも依存します。
- θ±c_end を固定した 2 本で数百局指し、指定が効き、幅が大きすぎて勝率が極端にならないかを見ます。数 nElo の差や幅の過小はこの局数では判断できません。
- 整数は `floor(v + U(0,1))` で期待値を保つように丸めます。fishtest の整数向けの目安 `c > 1` より小さい `c_end ≈ 1` でも使えます。整数刻みより細かい分解能が必要なときだけ 10 倍に拡大した表現を使います。
- 上下限は極端な値を防ぐために、USI の範囲内で広めに取ります。更新幅を小さくするには、項目ごとに `r_end` を下げるか、全体の `--mobility` を下げます。上下限を狭めて境界に張り付くと、片側の変化が勝敗に表れにくくなります。`values.csv` で張り付きを確認したら、必要に応じて範囲を広げます。
- USI の範囲を超える値を送ると、rshogi が値を補正するため、SPSA の内部値と実際に適用される値が食い違います。範囲を超えて調整するには、先にエンジンの範囲を変更して再ビルドし、起点も再生成します。
- 指数・比率・倍率・早期停止の閾値には有限値を使います。定数の計算、分母のアンダーフロー、摂動と最大勝敗和での更新量の上限の検査で、巨大な有限値も拒否されることがあります。

## 8. YaneuraOu と rshogi の間で値を移す

第8節と第9節の例で使う 4 ファイルは同梱されていません。[YaneuraOu-ScriptCollection の SPSA](https://github.com/yaneurao/YaneuraOu-ScriptCollection/tree/main/SPSA) から対象ビルドに合う `suisho10.params`、`suisho10.tune`、`tune.py`、`ParamLib.py` を取得し、リポジトリの [tune ディレクトリ](../../../tune/README.md) に置きます。

対応表は `tune/yo_rshogi_mapping.toml`（102 件）です。ここでは水匠の調整値 `suisho10.params` を使います。リポジトリのルートで必要なツールをビルドします。

```bash
cargo build --release -p tools --bin yo_to_rshogi_params --bin rshogi_to_yo_params \
  --bin check_param_mapping --bin build_param_mapping
```

```bash
./target/release/yo_to_rshogi_params --yo-params tune/suisho10.params \
  --base spsa_params/canonical.params \
  --mapping tune/yo_rshogi_mapping.toml \
  --output spsa_params/suisho10_converted.params
```

対応する項目には YaneuraOu の値を移し、`sign_flip = true` なら符号を反転します。対応しない rshogi の項目には `--base` の値（省略時は既定値）を使います。

どちらの変換方向でも、読み込み時に `value` 列を整数に丸めます。たとえば、調整済みの `state.params` や `final.params` を `--base` に指定すると、対応しない項目の `42.600000` は `43` になります。

以下は YaneuraOu のファイルの入力値と rshogi への変換結果です。後の 2 例では、YaneuraOu の式でその項を減算します。

- `Search_nullmove_2` (YaneuraOu: `+390`) ↔ `SPSA_NMP_MARGIN_OFFSET` (rshogi: `-390`)
- `Search_Extensions3_3` (YaneuraOu: `+212`) ↔ `SPSA_SINGULAR_DOUBLE_MARGIN_NON_TT_CAPTURE` (rshogi: `-212`)
- `update_all_stats_1c_2` (YaneuraOu: `+77`) ↔ `SPSA_STAT_BONUS_OFFSET` (rshogi: `-77`)

逆に変換する例です。`--base` で YaneuraOu 側の行順・上下限・刻みなどを引き継ぎ、省くと値を基に簡易生成します。rshogi 独自の `unmapped.rshogi` は出力に含めず、情報を表示します。

```bash
./target/release/rshogi_to_yo_params --rshogi-params "$RUN_DIR/final.params" \
  --base tune/suisho10.params --mapping tune/yo_rshogi_mapping.toml \
  --output tune/from_rshogi.params
```

### 対応表を確かめる

```bash
./target/release/check_param_mapping --mapping tune/yo_rshogi_mapping.toml \
  --yo-params tune/suisho10.params \
  --rshogi-params spsa_params/suisho10_converted.params \
  --yo-binary /path/to/YaneuraOu-tune-patched \
  --strict
```

- 表の両側の名前の重複、rshogi 名が `SearchTuneParams::option_specs()` にあるか、対応付けた 2 ファイルの値が合うかを確認します。探索定数が表にも `unmapped.rshogi` にも無ければ警告します。
- `--yo-binary` を省くと実行ファイルの検査を省けます。逆に `--mapping` と `--yo-binary` だけなら、`usi` で公開する名前と表の対応名・`unmapped.yo` の和集合を比べられます。追加された設定とビルド条件で消えた設定の両方が分かります。
- CI で `--strict` を付けると、値の不一致や実行ファイルとの不一致が 1 件でもあれば終了コード 1 になります。`worker_clear1` 系のように公開が条件付きなら、構成ごとに表を合わせるか、`--strict` を省いて警告件数を監視します。
- 上下限は別に `usi` で確認します。rshogi の範囲に収めてから符号を変えると、変換先の範囲から外れて値を受け付けないことがあります。

新しい対応を探すときは、正しい値の組から候補を抽出します。

```bash
./target/release/build_param_mapping --yo-params tune/suisho10.params \
  --rshogi-params spsa_params/suisho10_converted.params --output auto_mapping.toml
```

`[ambiguous]` の候補は `tune/suisho10.tune` と `crates/rshogi-core/src/search/tune_params.rs` の式を照合して選び、対応表を編集して再検査します。

## 9. YaneuraOu を調整する

### 調整用のエンジンを作る

通常の C++ の定数は USI で変更できません。[第8節](#8-yaneuraou-と-rshogi-の間で値を移す) の 4 ファイルを用意します。

`.tune` は対象のソース断片に `@` を付けたテンプレートです。`tune.py tune` が `%%TUNE_DECLARATION%%`・`%%TUNE_OPTIONS%%` の位置に `TUNE(SetRange(min, max), ...)` を挿入します。このマクロを通じて、Stockfish 由来の調整機構が対象の定数を USI オプションとして公開します。作業用のソースで実行してください。

```bash
cd /path/to/YaneuraOu
uv run /path/to/rshogi/tune/tune.py tune /path/to/rshogi/tune/suisho10.tune source/
git diff -- source/
cd source
make YANEURAOU_EDITION=YANEURAOU_ENGINE_NNUE TARGET_CPU=AVX2 -j"$(nproc)"
cp YaneuraOu-by-gcc /path/to/YaneuraOu-tune-patched
echo usi | /path/to/YaneuraOu-tune-patched | grep 'option name correction_value_1'
# option name correction_value_1 type spin default 9536 min 0 max 17734
```

`source/engine/yaneuraou-engine/yaneuraou-search.cpp` などが書き換わります。ビルド例は AVX2 用です。AVX512・NEON、HalfKP・HalfKAv2 などの NNUE、OS やコンパイラに合わせて YaneuraOu の Makefile・README や ScriptCollection を確認します。オプションが表示されないときはソースの差分とビルドした実行ファイルを確認します。

### エンジンの名前をそのまま使う

rshogi のルートに戻ります。`usi` で公開された名前が `.params` の 1 列目と合えば対応表は不要です。列 6・7 を設計して形式宣言付きの `tune/yo_canonical.params` を作ります。未確認のファイルに宣言だけを足さないでください。

```bash
RUN_DIR="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_yo_suisho10"

./target/release/spsa --run-dir "$RUN_DIR" --init-from tune/yo_canonical.params \
  --engine-path /path/to/YaneuraOu-tune-patched \
  --total-pairs 6400 --batch-pairs 32 \
  --concurrency 8 --threads 1 --hash-mb 256 --byoyomi 1000 \
  --startpos-file /path/to/openings.txt \
  --seed 1
```

- 実際のビルドで必要な `--usi-option Name=Value` を足します。同じバイナリの `runs/selfplay/<RUN>/meta.json` があれば参考にし、`EvalDir` または `EvalFile`、`FV_SCALE`、進行度ファイル、定跡の無効化（`BookFile=no_book` など）、遅延補正・最小思考時間・`PvInterval` を確認します。[時間管理の既定値](#3-時間制御を選ぶ) だけでは公平な条件にならない場合があります。
- 起点は書き換えません。`state.params` にも YaneuraOu 名と形式宣言が残り、同じ保存先に統計と値の履歴を出します。
- `--active-only-regex` は `tune/suisho10.tune` の `#context` に対応する `<context>_<番号>` から選びます。LMR と深さの閾値を組み合わせるなら `'^Search_(Decrease_reduction_for_PvNodes|Full_depth_search_threshold)_'` です。

| regex | 対象 |
|---|---|
| `'^correction_value_'` | 評価補正係数 (4 個) |
| `'^update_correction_history'` | 補正履歴更新係数 |
| `'^Search_razoring_'` | razoring 閾値 (2 個) |
| `'^Search_nullmove_'` | NMP margin (2 個) |
| `'^Search_Probcut_'` | ProbCut margin |
| `'^Search_Decrease_reduction_for_PvNodes_'` | LMR Step16 系（最大グループ） |
| `'^Search_Extensions[0-9]_'` | Singular extension margin |
| `'^Search_futility_value_'` | Step14 capture futility |
| `'^Search_Continuation_history_based_pruning'` | Step14 history-based pruning |
| `'^Search_Full_depth_search_threshold_'` | Step18 full depth threshold |
| `'^conthist_bonuses_'` | Continuation history weight (6 個) |
| `'^update_all_stats_'` | stat bonus / malus |
| `'^update_quiet_histories_'` | quiet history multiplier |
| `'^Search_static_evaluation_'` | evalDiff |
| `'^aspiration_window_'` | aspiration delta |
| `'^YaneuraOuWorker_(reduction\|clear[123])_'` | reduction table / history fill 初期値 |

### rshogi の名前で調整する

同じ例で新しい `--run-dir` を選び、`--init-from` を次の 2 引数に置き換えます。

```bash
--init-from spsa_params/suisho10_converted.params \
--engine-param-mapping tune/yo_rshogi_mapping.toml
```

送信直前に `SPSA_*` を `correction_value_1` などに変換し、必要なら符号も反転します。対応の無い名前は送りません。対象を絞る正規表現には rshogi 名を使います。

### 結果を YaneuraOu に焼き込む

`tune.py apply` は `.tune` とソースディレクトリを引数に取り、同名の `.params` を探します。見つからなくても 0 件のまま進むので `params_file :` の表示を確かめます。`final.params` は調整の正常完了時に原子的に確定する別ファイルです。再開後に `state.params` が更新されても、次に正常完了するまで `final.params` の内容は変わりません。元の `tune/suisho10.params` を保護するため、実行ごとの作業先に `final.params` のコピーを作ります。

```bash
WORK="$(cd "$RUN_DIR" && pwd)/apply"
mkdir -p "$WORK"
cp tune/suisho10.tune "$WORK/tuned.tune"
```

YaneuraOu 名で調整した場合は外部ツール用のコピーから形式宣言を除きます。

```bash
awk '!/^[[:space:]]*#/' "$RUN_DIR/final.params" > "$WORK/tuned.params"
```

rshogi 名で調整した場合は次の逆変換だけを行います。

```bash
./target/release/rshogi_to_yo_params --rshogi-params "$RUN_DIR/final.params" \
  --base tune/suisho10.params --mapping tune/yo_rshogi_mapping.toml \
  --output "$WORK/tuned.params"
```

どちらの場合も最後に次を実行します。

```bash
uv run tune/tune.py apply "$WORK/tuned.tune" /path/to/YaneuraOu/source/
```

マーカーが消え、`TUNE(...)` が定数に置き換わったことを確認して本番用にビルドします。作業用ソースを戻すには、ほかの変更が無いことを確かめて YaneuraOu のルートで `git checkout -- source/` を使います。中間値を試す場合も、更新され続ける `state.params` を直接使わず、`cp "$RUN_DIR/state.params" "$WORK/snapshot.params"` で固定してから同様に処理します。

## 10. LayerStacks の重みを調整する

学習済み NNUE の一部の係数を、元のファイルを変えず整数の差分として調整できます。[generate_net_spsa_params](generate_net_spsa_params.md) で係数と範囲を選び、同じ定義をエンジンの起動引数にも渡します。

```bash
cargo run --release -p tools --bin generate_net_spsa_params -- \
  --nnue "$SHOGI_DATA/nnue/base.bin" --output spsa_params/net.params
./target/release/spsa --run-dir runs/spsa/net-example \
  --init-from spsa_params/net.params --total-pairs 6400 --startpos-file openings.txt \
  --engine-args=--spsa-net-spec --engine-args=spsa_params/net.params \
  --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin"
```

番号は全結合層の重みのパディングも含めた `.bin` の格納順です。振り分け先があるときは `SPSA_NET_<kind>_b<bucket>_<index>`、無いときは `SPSA_NET_ft_b_<index>` です。

| kind | 対象 | bucket |
|---|---|---|
| `out_w` | output 層 weight (`i8`) | あり |
| `out_b` | output 層 bias (`i32`, index は `0`) | あり |
| `ft_b` | Feature Transformer bias (`i16`) | なし |
| `l2_w` | 第 2 FC 層 weight (`i8`) | あり |

`setoption` で差分を保存し、次の `isready` で元の `EvalFile` を読み直して全差分を 1 回適用します。同じ値の再送では読み直しません。生成時の SHA-256 のコメント行は `final.params` に残らないので、初期ファイルから取り出します。

```bash
expected_net_sha256="$(sed -n 's/^# .*sha256=\([[:xdigit:]]\{64\}\).*/\1/p' spsa_params/net.params)"
test "${#expected_net_sha256}" -eq 64 || exit 1
cargo run --release -p tools --bin apply_net_spsa_params -- \
  --nnue "$SHOGI_DATA/nnue/base.bin" \
  --params runs/spsa/net-example/final.params \
  --expected-net-sha256 "$expected_net_sha256" \
  --output "$SHOGI_DATA/nnue/tuned.bin" \
  --report runs/spsa/net-example/finalize.json
```

[apply_net_spsa_params](apply_net_spsa_params.md) は SHA-256 の照合、焼き込み、一時ファイルの読み戻し検証を順に行い、JSON に結果を出します。いずれもモデル全体をメモリに載せません。独立した seed で次の検定を行います。

## 11. 採用を決めて実戦で使う

正常に完了した `final.params` を、独立した seed と調整に使わなかった局面系列で基準と比べます。[tournament](tournament.md) の SPRT で仮説を 0 と +10 nElo に置き、`accept_h1` のときだけ採用します。`accept_h0` と `inconclusive` は不採用です。`--seed` の無い版では局面の選択を再現・独立化できません。

中間成績や θ の動きが良く見える時点を選ぶと効果を過大評価します。中間値を採用せず、複数の実行から最良の最終値を選んだ場合も多重検定に関わるため選択を記録します。未検証のまま大会に投入しないでください。

### rshogi-usi に読み込ませる

探索定数は rshogi 名が必要です。YaneuraOu 名で保存した場合は変換してください。次の簡易検査は宣言と空行を飛ばして最初の名前だけを確認するため、途中に YaneuraOu 名が混じっていても検出できません。

```bash
awk -F, '/^[[:space:]]*(#|$)/ {next} {ok=($1 ~ /^SPSA_/); exit} END {exit !ok}' "$RUN_DIR/final.params"
```

通常のビルドなら再ビルドせずに適用できます。探索の既定値に組み込まれた項目（Futility、Razoring、Null Move Pruning など）も値を置き換えます。

| 方法 | 指定例 | 適用の時点 |
|---|---|---|
| ファイルを明示（大会で推奨） | `setoption name SPSAParamsFile value /path/to/tuned.params` | 初回の `isready`。再設定したら次の `isready`。設定とログで使用ファイルを追える |
| 実行ファイルに同梱 | 隣に正確に `spsa.params` という名前で置く。シンボリックリンクでもよい | 明示パスが無いとき初回の `isready` で読み込む |
| 個別設定 | `setoption name SPSA_FUTILITY_MARGIN_BASE value 89` | 受信時にすぐ適用 |

探索定数の型には `int` を使います。`spsa` は現在値を小数点以下 6 桁で書き出し、エンジンは `int` の値を四捨五入して読み込みます。それ以外の型では整数の文字列だけを受け付けるため、`1.000000` も読み飛ばします。3 列に満たない行や値を数値に変換できない行は警告なしで読み飛ばされ、未知の項目名も警告に出ません。

`engine_options.txt` で固定した項目はファイルの読み込み時に除外され、個別の `setoption` でも上書きできません。固定されていない既知の項目は、`[[NOT USED]]` が付いていてもその印を取り除いて適用します。実戦で適用したくない項目はファイルから行ごと削除してください。

固定されていない同じ項目には、後から適用した値が残ります。初回の `isready` より前の個別指定はファイルで上書きされ、その後に送れば再読み込みまで残ります。

ファイルから 1 件以上適用したときだけ `info string SPSA params loaded: N parameters from <path> (clamped: M)` が出ます。N が予定の適用件数と一致するか確認してください。YaneuraOu 名など認識できない項目は適用されず、`unknown SPSA parameters` の警告に名前が出ます。M が 0 以外なら、範囲外の値を上下限に収めています。該当行と生成時の範囲を確認してください。

個別の `setoption` では `SPSA params loaded` は出ません。範囲外の値を補正したときだけ、値ごとに `info string Warning: ... clamped to ...` が出ます。

### トーナメントと CSA クライアント

- tournament の `--engine-params-file "0:spsa_params/tuned.params"` は先頭のエンジンに個別の `setoption` として展開します。`--engine-usi-option "INDEX:Name=Value"` で個別指定もできます。相対パスは起動場所が基準です。
- 同じバイナリを複数回登録するときは、全エンジンに異なるラベルが必要です。2 本なら登録順に `--engine-label tuned --engine-label base` を指定します。実行ファイルの隣の `spsa.params` が両方に読み込まれないよう外します。ファイルを明示するには `--engine-usi-option "0:SPSAParamsFile=/path/to/tuned.params"` を使います。
- `csa_client` はファイルを直接読みません。設定の各キーを起動時に `setoption` で送ります。`SPSA_*` も列挙できますが、ファイル指定が簡単です。`--options "K=V,..."` で同名キーを上書きできます。

```toml
[engine.options]
USI_Hash = 1024
Threads = 8
EvalFile = "eval/nn.bin"
SPSAParamsFile = "/path/to/tuned.params"
```

配布用の値は別の Git リポジトリで管理し、追跡対象外の `spsa_params/` から参照すると `git pull` で更新できます。両リポジトリが同じ親の下にある例です。

```bash
mkdir -p spsa_params
git -C ../params-repo pull
ln -snf ../../params-repo/spsa/tuned.params spsa_params/tuned.params
```

## 12. 出力を読んで調整の進みを確かめる

開始前に 500〜1000 組を目安に確認時点を決め、原則として観察にとどめます。[出力の読み方](spsa.md#出力の読み方) と合わせて確認します。

| 見るもの | 確認すること |
|---|---|
| `values.csv` | 現在値が動いているか、上下限に張り付いていないか |
| `stats.csv` の `avg_abs_shift`・`avg_abs_update`・`max_abs_update` | 摂動と更新の大きさが想定どおりか。調整対象数は `active_params`、更新対象数は `updated_params` で確認する。後者は `c_end` の絶対値が `f64::EPSILON` 以下の項目を除き、更新量が 0 の項目も数える |
| `usi` の応答とエンジンの受信ログ | 対象名・上下限と `setoption` の適用値。起動時の要約だけでは適用を確認できない |

通常の調整で対象数が 0、対象の `c_end` が 0、値が適用されない、全項目の小数の現在値が一度も動かないなど、確認できた異常があれば調べます。ランダムな向きで勝敗和が相殺されるので、差が見えないだけで打ち切らず、幅が小さすぎる疑いは次の `c_end` を決めるときに使います。更新量が小さいだけでも収束や棋力の向上は判断できません。

batch で自動停止する場合は次の 3 つを一緒に使います。両指標が閾値以下の状態が指定回数続くと止まります。初回は指定せず、枝刈りは感度が高く履歴初期値は低いなどの違いを観察してから決めます。

```bash
--early-stop-avg-abs-update-threshold 0.02 \
--early-stop-result-variance-threshold 0.002 --early-stop-patience 5
```

0.02 は更新量の絶対値の平均、0.002 は `|raw_result| / batch_pairs` の目安で、いずれも未較正です。後者は勝敗和の絶対値を組数で割った値（0〜2）で、統計的な分散の推定値ではありません。1 組なら 2 勝・2 敗は 2、1 勝 1 分は 1、1 勝 1 敗・2 分は 0 です。閾値を半分に換算する必要はありません。小さな閾値でも勝敗が釣り合うたびに条件を満たす点に注意してください。

## 13. 同期実行を再開する

新規実行は `runs/spsa/<日時>_<用途>` のように分けます。次の表は batch の起動と async の新規開始に使います。

| `state.params` | 指定 | 結果 |
|---|---|---|
| 無い | `--init-from PATH` のみ | 起点をコピーして開始。それ以外の組み合わせはエラー |
| ある | `--resume`（batch） | 状態のハッシュと再開情報を照合して続行。`--init-from PATH` もあれば差を表示 |
| ある | `--init-from PATH --force-init` | 既存の結果を破棄して起点から開始 |
| ある | `--use-existing-state-as-init` のみ | 外部生成した状態などをそのまま初期値として開始 |
| ある | 指定なし、または `--init-from PATH` のみ | 誤って初期化しないようエラー |

`--resume` と `--force-init` は排他です。`--use-existing-state-as-init` とほかの 3 指定も併用できません。`.lock` は通常終了時や panic の終了処理で消えます。電源断や強制終了後に残ったら、ホスト名、PID、開始時刻から対象の終了を確認して `--force-unlock` を使います。実行中のロックを消すと状態や再開情報が壊れます。

### 続きから指す

- 初回の引数に `--resume` を追加します。`--seed` は batch の `meta.json` に無く、省略すると再開時にも新しく選ばれます。ログの `using base seed` と同じ値、同じ対象・対局条件・棋譜設定を使います。
- `--init-from` も渡すと共通の名前について差の絶対値を起点の `c_end`（正でなければ 1）で割って表示します。通常は差があっても続行します。自動実行などで `--strict-init-check` を付けると中央値が 0.5 以上または最大値が 5 以上で止まります。
- 総組数、バッチの組数、更新条件はそろえます。総組数を延ばすなど意図的に変えるときは `--force-schedule` を使えますが、バッチの組数の変更は避けます。完了組数や完了バッチ数が予定を超える場合、途中で「完了バッチ数 × バッチの組数」が完了組数と合わない場合は強制できません。
- 最終バッチが端数のまま完了した場合、総組数を増やしても予定バッチ数が同じなら追加対局はありません。たとえば 1 バッチ 8 組で 10 組を終え、12 組に延ばしても予定は 2 バッチのままです。17 組に延ばすと予定は 3 バッチになり、完了した 2 バッチに必要な 16 組と実績の 10 組が合わず、`--force-schedule` を付けても再開できません。
- v3 の再開情報は単一 seed・偶数局の反復を前提に、反復番号を引き継ぎ、`完了反復数 × --batch-pairs` で完了組数を復元します。過去の総局数と完了反復数から推定できる 1 バッチの組数が `--batch-pairs` と異なる場合は、再開を拒否します。`--force-schedule` でこの不一致を許容できますが、更新に使う完了組数が実績とずれるおそれがあります。直下の `stats.csv` と `stats_aggregate.csv` は `.v3.csv`（重複時は番号付き）に退避し、`values.csv` は追記します。外部の出力先は退避しません。複数 seed の実行は新しく始めます。

### 起点からやり直す

`--force-init` は [入力検査](spsa.md#うまくいかないとき) 後に使用する再開情報（`--meta-file` があればその指定先）を消し、削除に失敗すると止まります。直下の統計・履歴・`final.params` も削除します。この 3 件の削除に失敗しても、警告を出して続行します。その後、`--init-from` の内容を `state.params` と同じディレクトリの一時ファイルにコピーし、`state.params` を原子的に置き換えます。ただし、古い `final.params` が残っていると再度削除を試み、失敗すると起動を中止します。外部指定の CSV は削除対象外でも、新規出力を開くと内容を切り詰めます。出力しない外部ファイルは残るので、完全に初期化するときは別途退避します。新規実行では古い最終値や棋譜を引き継ぎません。

再開情報が古い、破損した、更新条件を大幅に変えるといった場合は、別の作業先で値だけを引き継げます。最終値が無い場合は `state.params` をコピーします。

次の例は `# spsa-format: c-end-r-end-v1` の宣言付きファイルを使います。未宣言の場合は、列 6 が `c_end`、列 7 が `r_end` だと確認できた場合に限り `--assume-c-end-r-end` を追加してください。列の意味が異なる場合は先に [移行](#7-params-ファイルの形式と移行) してください。

```bash
cp "$RUN_DIR/final.params" spsa_params/seed_from_oldrun.params
NEW_RUN="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_restart"
./target/release/spsa --run-dir "$NEW_RUN" --init-from spsa_params/seed_from_oldrun.params \
  --total-pairs 6400 --batch-pairs 8 --seed 1 --startpos-file openings.txt \
  --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin"
```

完了数と履歴は引き継がず k=0 の大きな摂動から始まるので、同じ領域に戻るまで数十バッチかかることがあります。両方の CSV が必要なら手元で結合します。

### 通信障害と停止

- batch では異常終了、パイプ切断、`usi`・`isready` の応答待ちの期限超過、ノード数固定時の探索期限超過で、その worker のエンジン 2 本を起動し直します。起動と初期化の失敗も `--engine-retries` に数えます。同じ 1 局の局面・色・`game_id`・初期の時計・確定した両側の値を使い、乱数を引き直さず成功分だけを 1 回数えます。標準エラー出力の `retry batch=... game_id=... attempt=... cause=...` の `attempt=2` は最初の再試行です。
- `resign`・`win`・`illegal_move`・`no_bestmove`・時計の `timeout`・`max_moves`・`sennichite`・`sennichite_perpetual_check` と局面構築エラーは再試行しません。
- `--nodes` の期限に達したら `stop` を送り、`--timeout-margin-ms` の間だけ応答を回収します。遅いだけでも応答が無くても、期限後の `bestmove` は勝敗に使わず再試行します。この探索期限は通常の tournament 対局と自己対局の backend では無効です。spsa に `--depth` はありません。
- 停止時は探索を即座に中断せず終了を待ちます。ほかの行が届いても `usiok` と `readyok` は各 120 秒、初期化は最大 240 秒です。`quit` 後 300 ミリ秒待って強制終了します。`quit` を含む標準入力への同期書き込みが止まる場合、終了時間は保証できません。
- 最初のバッチ前に完了 0 組の v4 再開情報を保存します。エンジン障害で通常のエラー終了なら状態・再開情報・CSV は直前のバッチまで残り、新しい最終値は作りません。同じ条件で再開すると CSV は重複しません。状態から再開情報までの保存途中の異常終了や、小数 6 桁からの軌跡の完全な復元は保証しません。乱数列は seed とバッチ番号で決まりますが、エンジンの定跡乱数や `usinewgame` 後も残る状態は再起動で変わり得ます。

## 14. 非同期の運用

### 非同期で更新する

```bash
RUN="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_async"
./target/release/spsa --dispatch async --run-dir "$RUN" --init-from spsa_params/canonical.params \
  --total-pairs 20000 --concurrency 24 --seed 1 --nodes 1000000 \
  --startpos-file openings.txt --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin"
```

- 組ごとに独立した摂動を加え、各組の結果で θ を更新する基本方式は fishtest と共通です。
- 手元の worker 数 W は並列数と残り組数の小さい方で、エンジンは 2W 本です。各 worker が同じ設定と開始局面で先後を入れ替えて順に 2 局指します。割り当て時の `dispatch_k` の係数と 2 局の勝敗和で更新します。乱数は組番号をバッチ番号とした `--batch-pairs 1` と同じで、1 並列で対局結果が同じなら θ も一致します。並列実行では、遅れの制約を満たす結果から受信順に適用するため、更新順が変わり得ます。
- `--batch-pairs`・旧局数指定・早期停止・`--force-schedule`・`--strict-init-check`・再開情報と CSV のパス変更は使えません。総組数は必須です。
- 割り当てから適用までの完了組数の差を `--max-lag`（L）以下に保ちます。既定の並列数の 4 倍は未較正です。[保留の条件](spsa-internals.md#非同期で適用を保留する条件) で、予算が残っても次を割り当てられず、空きと保留があり、最古の組が今の試行中に L 件以上に追い越されると、停滞と判定します。受信済みで未処理の結果があれば、先に処理して停滞が続くか再判定します。停滞が続き、未処理の結果がなければ状態を保存して止まります。終盤の空きだけでは止まりません。`meta.json` の `status: stopped` と `stop_reason` を見ます。
- 通信・起動・初期化の失敗や探索期限超過では `--engine-retries` 回まで組全体を指し直します。分散時の追加試行数は各 worker の起動コマンドで指定します。第 1 局だけは採りません。使い切ると `attempt_failed` を記録し、同じ確定値・開始局面・`dispatch_k` で次の試行に進みます。`--max-pair-attempts` に達すると状態を保存して止まります。失敗数は再開後も残ります。同じ上限で再開すると、その組を指し直す前に再び止まります。原因を調べ、上限を引き上げてから再開します。

## 15. 再開に必要なファイル

### 非同期の再開と写しの照合

| 生成物 | 内容 |
|---|---|
| `journal.jsonl` | 追記専用の記録。`dispatch` (確定値)・`received` (2 局の結果)・`accept` (適用順)・`attempt_failed`・`duplicate`・`calibration` (17 節)・`worker_joined` (18 節) |
| `snapshots/snapshot-NNNNNN.json` | θ と照合用の状態。`snapshot-000000.json` は開始時の θ と パラメータ定義で、常に残す。ほかは最新 2 世代 |
| `meta.json` | format v5。seed・L・schedule・定義と対局条件の照合情報・spsa の SHA-256・最新 snapshot・status |
| `stats.csv` / `values.csv` | journal から作る派生物 |
| `games.jsonl` | 確定した局の棋譜。16 節 |
| `state.params` | 最新 snapshot の θ (小数 6 桁の表示用)。resume は読まない (無くても壊れていても再開できる) |
| `final.params` | 完走時の θ |
| `remote/w<番号>.log` | `--remote-worker` の各 worker の stderr (追記)。18 節 |

`--dispatch async --resume` で再開します。seed は省略するか保存値とそろえます。初期状態は第 0 世代から読むため `--init-from` は使いません。journal を先頭から再生し、最新 snapshot の位置でビット単位の一致を確かめます。受信済みの保留結果は残し、実行途中の組は失敗数を増やさず同じ値で指し直します。末尾の書きかけだけを切り詰め、途中が壊れていたら止まります。

次の条件を変えるときは新しい作業先が必要です。強制する指定はありません。

- 総組数、更新条件（ビット単位）、L、パラメータの順序・型・範囲・`c_end`・`r_end`・調整対象と適用対象、棋譜記録の有無
- spsa とエンジンの実行ファイル、起動引数、既定値を補った USI 設定（順番・パス文字列と参照ファイルの SHA-256）、名前の対応表。暗黙の `eval/nn.bin` は識別できないので `EvalFile` に絶対パスを推奨します。相対パスは同じディレクトリから起動します。
- 局面集の内容・`--sfen`・抽選の有無、ノード数・秒読み・持ち時間・加算、スレッド数・ハッシュ容量・総手数・探索期限・時間切れの猶予、裁定、NPS 補正の有無・基準 NPS・測定方法の版

再開時には試行上限、時間切れ率と分母の下限、保存間隔、NPS の足切り比率（`--min-nps-ratio`）を変えられます。通常運転中のプロセスの異常終了からは再開できます。ファイルの置き換えを永続化するため、Unix でのみ親ディレクトリに対して `fsync` を実行します。電源断からの復旧を保証するのは Linux のみで、新規開始や強制初期化の途中は対象外です。batch と async の間で再開方式は切り替えられません。

実行中に写しを作るには、`meta.json` → `snapshots/snapshot-000000.json` → 再開情報が指す snapshot → `journal.jsonl` の順にコピーします。最新 2 世代が入れ替わって必要なファイルが消えたら最初から取り直します。同じ実行ファイルと評価関数などを用意し、再開の引数に `--verify-resume` を足し、**写し先だけ**を指定します。末尾断片は無視し、journal を変更しません。実行中の元に `--force-unlock` と一緒に使うとロックを消し、CSV を置き換え、以後の追記が元のファイルに残ってしまいます。

## 16. 棋譜の記録と回収

[棋譜と摂動の記録](spsa.md#棋譜と摂動の記録) は既定で有効です。`--no-game-records` の有無は再開時もそろえ、初期化で記録が空になるので回収先も実行ごとに分けます。

- 再開情報、async の snapshot と journal を先に、棋譜を後に回収します。棋譜は確定前に書かれるため、この順なら確定した局がそろいます。未確定の末尾は再開情報や journal と照合して除きます。摂動の復元には第 0 世代と再開情報、使った場合は対応表も残します。
- `games.jsonl` と `batches.jsonl` は追記だけなので rsync の `--append` で差分を取れます。`--append-verify` は毎回両側の全体を照合するため、数百 MB を頻繁に回収すると負担になります。再開時に末尾を切る journal と作り直す CSV は通常の同期を使います。

## 17. Fischer と NPS による時計の補正 (`--nps-scaling`)

async の Fischer 対局では、fishtest と同じ方式で時計を補正します。指定時間を基準 NPS での時間とし、持ち時間と加算時間の両方に `倍率 = 基準 NPS ÷ 実測 NPS` を掛けて探索量をそろえます。速い機械ほど短く、遅い機械ほど長くなります。`--nodes` は使えません。`Threads` は `--threads` で指定します。

```bash
RUN="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_scaled"
./target/release/spsa --dispatch async --run-dir "$RUN" --init-from spsa_params/canonical.params \
  --total-pairs 20000 --concurrency 23 --threads 8 --hash-mb 256 --cpu-affinity numa \
  --btime 120000 --binc 2000 --nps-scaling --mobility 0.2 --startpos-file start_sfens_ply24.txt \
  --max-moves 320 --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin" RoundUpToFullSecond=false
```

### 17.1 NPS の測定

[tournament](tournament.md#機械の速さによる時計の補正---nps-scaling) と同じ `spsa-bench-v1` です。局面・深さ・集計方法を識別する `bench_version` を再開時にも照合します。局面・深さ・集計方法のいずれかを変更したら `bench_version` を上げます。

- 手元では並列数と再生後の残り組数の小さい方を枠数とし、全枠を同時に動かします。各枠で本番と同じ 2 本を起動し、スレッド数、ハッシュ、USI 設定、引数、CPU 配置、環境変数による NNUE の共有条件をそろえます。探索するのは plus だけです。再開でも第 0 世代の θ を使います。
- [benchmark](benchmark.md) の既定 4 局面を、毎回 `usinewgame` を送って `go depth 12` で 1 周してから `go depth 16` で 1 周測ります。1 局面が 600 秒を超えるか nodes の報告が無いと失敗します。
- 各枠で報告された nodes の合計を `go` から `bestmove` までの合計秒数と Threads で割り、枠間の平均を取ります。実測 NPS ÷ 基準 NPS が `--min-nps-ratio` 未満なら較正を書かずに止めます。

### 17.2 時計の決め方と記録

- `btime` と `binc` はそれぞれ基準値に倍率を掛けて四捨五入し、元が 0 でなければ最低 1 ミリ秒とします。先後で共通です。起動時には、手元で測定した場合は `clock: btime=... binc=... (reference ... x scale ...; measured ... nps/thread, reference ...)`、分散時は各 worker について `worker 名前: btime=... binc=... (scale ..., measured ... nps/thread)` と表示します。途中の NPS で倍率は変えません。`--timeout-margin-ms` は補正しないので、短い時計で大きすぎないか確認します。
- 較正 1 回につき journal の `calibration` に 1 行記録し、`meta.json` の `tc_calibrations` にも保存します。項目は `index`・`bench_version`・`reference_nps`・`measured_nps`・`slot_nps`・`scale`・`reference_btime`・`reference_binc`・`btime`・`binc`・`bench_depth`・`warmup_depth`・`bench_positions`・`threads`・`slots`・`host`・`measured_at_utc` です。再開ごとに journal から履歴を復元します。
- `dispatch` の `clock: {btime, binc, calibration}` を同じ試行の両局に使います。再試行で時計を引き継ぐ条件は次節を参照してください。

### 17.3 別の機械で再開する

完走済みなら測定しません。それ以外は基準の時計・基準 NPS・測定の版を保ち、新しい組には再開時の倍率を使います。

中断した組と再試行待ちの組に元の時計を使うのは、一度も分散実行していない場合だけです。この場合は別の機械に移っても元の時計を保ちます。分散実行中、または journal に `worker_joined` の記録がある場合は、指し直す機械の時計を使います。手元に切り替えた後、さらに手元で再開した場合も同様です。

足切りに掛かっても再開では再生で確定した分だけが残り、別の機械で続けられます。新規実行でも古い journal と snapshot を消す前に止まりますが、`--force-init` で先に消す再開情報・CSV・最終値と、起点で置き換える現在値は保護されません。

### 17.4 時間切れと 1 局の上限

- 時計の `timeout` は通常の勝敗として更新に使います。秒読みでも数え、時間切れ局数が `max_timeout_rate × max(受信局数, timeout_rate_min_games)` を超えると状態を保存して停止します。既定では最初の 1000 局で 5 局までです。`meta.json` の `received_games`・`timeout_games` は journal から復元します。`status: stopped` で `stop_reason` が `timeout rate: ...` なら原因を調べ、上限を上げて再開するか新規に始めます。超えたままなら残り 0 組でも止まります。
- Fischer の 1 局の実時間上限は、補正後の時計で計算した fishtest の基準値 `持ち時間 × 3 + 加算 × 200` の 2 倍です。時計が 0 でも猶予内で指し続ける場合に備えて各探索の前後に調べます。上限に達したら、1 手の時間切れ判定に優先して `game_time_limit` とし、勝敗や時間切れ率に含めずに組を指し直します。追加試行を使い切ると `attempt_failed` に `game_time_limit: ...` を残します。
- 1 局の上限に達していない場合、1 手の期限（残り時間 + 加算 + 猶予）までに応答がなければ、時間切れとして数えます。通常の終局理由は `received` の `games[].reason` と棋譜の `reason`、障害は `attempt_failed` で確認します。

### 17.5 両側の評価の一致による裁定 (`--adjudicate-agreement`)

`--adjudicate-agreement "movecount=N,score=X"` で、両者がそれぞれ直近 N 手（合計約 2N 手）にわたり同じ側の優勢を X cp 以上と判定すると `adjudication_agreement` で終局します。USI の報告では勝つ側が +X 以上、負ける側が −X 以下です。距離不明の `score mate +` / `-` も閾値を超えた扱いです。上下界付き、評価の欠落、条件外の値でその側の連続を切ります。

[tournament の裁定](tournament.md#ルールによる自動終局) と共通です。tournament の保存ログに [`analyze_selfplay --adjudication-sweep` による後付け集計](analyze_selfplay.md#評価値の一致による裁定の後付け集計) を使い、不一致率と短縮手数の割合から決めます。有無と N・X は再開時にも採用の SPRT にもそろえます。

### 17.6 rshogi の秒単位の時間管理 (`RoundUpToFullSecond`)

rshogi は既定で思考時間を秒境界に切り上げ、最低思考時間に 1 秒の下限を設け、残り時間の見積もりから 1 手 1 秒を引きます。短い時計では消費時間が秒単位に張り付くので、`--usi-option RoundUpToFullSecond=false` でこの 3 つを外します。Fischer の `MinimumThinkingTime=0` も 0 ミリ秒として効きます。NetworkDelay と残り時間の制約は残ります。大会や floodgate など秒単位で数える対局では既定の `true` を使います。

## 18. 別の機械の worker (`--remote-worker`)

Unix の管理側（coordinator）が θ と journal、snapshot を持ち、`sh -c` で起動した各 worker に標準入出力の JSON 行で組を渡します。対局は各機械で完結し、通信の往復は時計に入りません。管理側はエンジンを起動せず、管理側の並列数と CPU 配置は使いません。

```bash
RUN="runs/spsa/$(date -u +%Y%m%d_%H%M%S)_remote"
W='/path/to/spsa --worker-stdio --engine-path /path/to/rshogi-usi --concurrency 15 --threads 1 --hash-mb 256 --btime 20000 --binc 200 --nps-scaling --startpos-file /path/to/startpos.txt --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin" RoundUpToFullSecond=false'
./target/release/spsa --dispatch async --run-dir "$RUN" --init-from spsa_params/canonical.params \
  --total-pairs 20000 --btime 20000 --binc 200 --nps-scaling --startpos-file startpos.txt \
  --threads 1 --hash-mb 256 --usi-option EvalFile="$SHOGI_DATA/nnue/base.bin" RoundUpToFullSecond=false \
  --remote-worker "ssh -o ServerAliveInterval=30 -p 12345 user@host1 '$W'" \
  --remote-worker "ssh -o ServerAliveInterval=30 -p 23456 user@host2 '$W'"
```

- 接続先でも `SHOGI_DATA` を設定します。管理側の `--engine-retries` は転送されないため、追加試行数は各 worker の起動コマンドで指定します。管理側と同じ対局条件（引数、USI 設定、スレッド数、ハッシュ、時計と猶予、ノード数と期限、総手数、開始局面、対応表、裁定、NPS 補正と基準）を渡します。ファイルを指す USI 設定は内容の SHA-256 で比較するのでパスが違っても構いません。ディレクトリや起動引数のパスは文字列をそろえます。
- 管理側にも照合用の実行ファイルと評価関数を置きます。エンジンは管理側と同じ SHA-256 か `--allow-worker-engine-sha256` で許した別ビルド（AVX-512 版など）を使います。spsa 自体の一致は worker では検査しないので同じビルドを置きます。初期値・摂動後の値・局面番号は管理側が送り、worker は起点ファイルを読みません。
- 条件が違うと標準エラー出力に項目名と双方の値を出し、その worker を外します。全台が `ready` になるか外れるまで待ち、参加枠の合計の 4 倍を L の初期値にします。参加 0 台なら NPS の足切りと同じ段階で止まります。
- `--nps-scaling` を指定した場合、各 worker が自分の枠数で NPS を測り、下限未満なら外れます。参加する worker ごとに `calibration` を 1 行記録し、`host` は `w<番号> <hostname>` とします。指し直すときは担当する機械の時計を使うため、試行ごとに `dispatch` の `clock` が変わることがあります。補正なしでは `calibration` 行も `dispatch` の `clock` も記録しません。
- `worker_joined` に指定順の名前（`w1`、`w2` など）、ホスト名、枠数、エンジンと spsa の SHA-256 を記録します。NPS 補正時のみ較正番号も記録します。標準エラー出力は `remote/w<番号>.log` に追記します。
- 管理側は worker の標準出力の各行から先頭の空白を除き、`{` で始まる行を通信メッセージとして解析します。JSON が壊れている場合やメッセージの形式が違う場合は切断扱いです。`{` で始まらない行は読み飛ばし、空白だけの行と空行を除いて先頭 200 文字までを管理側の標準エラー出力に表示します。
- worker は 30 秒ごとに、管理側はほかの送信が 30 秒間なかったときに生存通知を送ります。出力終了、通信行の破損、無通信の期限超過、致命的エラーではそのプロセスグループを止め、`remote worker w<番号> lost: ...` を記録します。失敗上限に数え、残りの機械で組を指し直します。全台が切れると状態を保存して止まります。再接続や途中参加はできないので、構成を指定し直して再開します。
- 管理側が終了して標準入力が閉じると worker も対局を止めます。半開きなら `--remote-timeout-sec`（`init` 前は 300 秒）で止まり、測定中なら現在の局面を終えて止まります。`ServerAliveInterval` を設定し、再開前に古い worker が CPU を使っていないか確認します。
- 完走済みなら worker は起動しません。分散実行を `--remote-worker` なしで再開すると手元で続け、中断した組にも手元の時計を使います。以後も `worker_joined` の記録が残るため、再開のたびに指し直す機械の時計を使います。

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| `engine read timeout` | `printf 'usi\nisready\nquit\n' \| ./target/release/rshogi-usi` で起動を確認。初期化時の異常終了、評価関数のパス・サイズ、進行度ファイルや USI 指定の不足を調べる |
| `games.jsonl` の `"reason": "timeout"` | 対局中の時間切れ。秒読み（`--byoyomi`）、Fischer の持ち時間・加算（`--btime`・`--binc`）、または判定の猶予（`--timeout-margin-ms`）を延ばす場合は、新しい作業先で始める |
| 値が変わらない | `usi` の `option name X` を確認。YaneuraOu に rshogi 名を渡す場合は対応表を指定。`unmapped.rshogi` は送らない |
| 変換時の範囲外警告 | 両方向とも `--strict-range` でエラーにできる。転記元に合わせて `--base` の範囲を USI の範囲内で広げるか、対象を対応表から外す |
| `init/resume 設定エラー` | 既存状態があれば続行は `--resume`、破棄は `--init-from` と `--force-init`。指定ミスなら新しい保存先にする |
| `meta format version 不一致`・`param 名集合が meta と不一致です` | 方式と `state.params` の名前を確認。強制せず、復元できなければ値だけを別の作業先に移す |
| `matched --active-only-regex but are unmapped` | rshogi 独自の項目なら対処不要。対応がある場合は `[[mapping]]` に追加する |
| `check_param_mapping --yo-binary` で YaneuraOu 側にだけ名前がある | ビルド構成と `tune.py` の対象を確認し、対応する項目は `[[mapping]]`、独自の項目は `unmapped.yo` に追加する |
| `avg_abs_update` が下がらない | 局面集を増やすか替え、対象を絞る。バッチの組数を 8 から 16 に倍増するか総組数を増やす。seed を変えた独立の 3〜5 回の統計も比べる |

## 関連資料

- [全オプションと記録形式](spsa.md)
- [探索パラメータの一覧と計算式](spsa-internals.md)
