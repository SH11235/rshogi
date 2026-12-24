# spsa — 探索パラメータの既定値と更新の詳細

[spsa](spsa.md) の調整対象を名前から探すための一覧です。実行の流れは [運用手順](spsa_runbook.md) を参照してください。

## グループ別に選ぶ

`--active-only-regex` に次の正規表現を渡します。件数は [探索定数の定義](../../rshogi-core/src/search/tune_params.rs) にある 215 項目をすべて使える場合です。手元のビルドと違うときは、そのビルドの `SearchTuneParams::option_specs()` と生成したファイルを確認してください。

| regex | 対象グループ | 個数 | 説明 |
|---|---|---|---|
| `'^SPSA_LMR_'` | LMR | 31 | Late Move Reductions（テーブル係数、Step16 調整等） |
| `'^SPSA_SINGULAR_'` | Singular Extension | 22 | SE 深さ・beta margin・double/triple extension |
| `'^SPSA_PRIOR_'` | Prior Countermove | 16 | prior quiet/capture countermove bonus |
| `'^SPSA_S14_'` | Step 14 枝刈り | 12 | capture futility, quiet futility, SEE, history pruning |
| `'^SPSA_CONT_HIST'` | Continuation History | 9 | cont history 初期値 + bonus weight (ply 1〜6) |
| `'^SPSA_CORR'` | Correction | 27 | correction value weight + history 更新係数 |
| `'^SPSA_FAIL_HIGH_'` | Fail-High History | 8 | fail-high continuation bonus weight |
| `'^SPSA_NMP_'` | Null Move Pruning | 12 | NMP margin, reduction, verification depth |
| `'^SPSA_FUTILITY_'` | Futility Pruning | 5 | futility margin, improving/opp_worsening 調整 |
| `'^SPSA_EVAL_DIFF_'` | evalDiff | 5 | static eval 差分の clamp, offset, history 係数 |
| `'^SPSA_UPDATE_ALL_'` | History 更新スケール | 7 | quiet/capture bonus/malus, early refute |
| `'^SPSA_STAT_BONUS_'` | Stat Bonus | 5 | stat bonus depth 係数, 上限, TT bonus |
| `'^SPSA_STAT_MALUS_'` | Stat Malus | 4 | stat malus depth 係数, 上限, move count |
| `'^SPSA_PROBCUT_'` | ProbCut | 4 | β マージン、基礎縮約量、動的縮約量の除数 |
| `'^SPSA_IIR_'` | IIR | 4 | Internal Iterative Reductions 閾値 |
| `'^SPSA_S18_'` | Step 18 Full Depth | 3 | full depth 判定閾値 |
| `'^SPSA_PAWN_HIST'` | Pawn History | 3 | pawn history 初期値 + 正負乗算 |
| `'^SPSA_LOW_PLY_HIST'` | Low Ply History | 3 | low ply history 初期値 + 乗算 + offset |
| `'^SPSA_RAZORING_'` | Razoring | 2 | razoring 閾値 |
| `'^SPSA_ASP_'` | Aspiration Window | 5 | aspiration delta, mean squared 除算 |
| `'^SPSA_TT_MOVE_'` | TT Move | 2 | TT move bonus/malus |
| `'^SPSA_DRAW_'` | Draw Jitter | 2 | 引き分けスコア揺らぎ |
| `'^SPSA_QS_'` | QSearch | 3 | 静止探索の futility と SEE による枝刈り |
| `'^SPSA_TT_CUTOFF_'` | TT Cutoff | 4 | TT cutoff cont history penalty + quiet bonus |
| `'^SPSA_SMALL_PROBCUT_'` | Small ProbCut | 1 | small ProbCut beta margin |
| `'^SPSA_MAIN_HIST'` | Main History | 2 | main history 初期値 + 探索の始めの減衰 |
| `'^SPSA_LMP_'` | Late Move Pruning | 2 | 静かな手を打ち切る手数の式 |
| `'^SPSA_CAPTURE_HIST'` | Capture History Init | 1 | capture history 初期値 |
| `'^SPSA_DEPTH_LIVENESS_'` | 深さの進み | 2 | ノード数と連続回数 |
| `'^SPSA_SEEK_MATE_'` | 詰み探索 | 1 | 閾値の基準 |
| `'^SPSA_QUIET_DECAY_[A-Z]+$'` | 無進展手数による減衰 | 2 | 有効化する場合は `SPSA_QUIET_DECAY=1` を固定 |
| `'^SPSA_OPENING_TIME_'` | 序盤の思考時間 | 3 | 手数、初手の倍率、前回の評価値の閾値 |
| `'^SPSA_HIST_SURPRISE_'` | 履歴 | 1 | 深さの加算 |

複数のグループを一緒に調整する例です。

```bash
# 枝刈り系をまとめて（50 個）
--active-only-regex '^SPSA_(LMR|FUTILITY|NMP|RAZORING)_'

# correction + history 初期値（32 個）
--active-only-regex '^SPSA_(CORR|MAIN_HIST_INIT|CAPTURE_HIST|CONT_HIST_INIT|PAWN_HIST_INIT|LOW_PLY_HIST_INIT)'

# Step14 + Step18（15 個）
--active-only-regex '^SPSA_S1[48]_'

# history 更新系全般（36 個）
--active-only-regex '^SPSA_(STAT_|CONT_HISTORY_|LOW_PLY_HISTORY_|PAWN_HISTORY_|FAIL_HIGH_|UPDATE_ALL_)'

# aspiration + TT + evalDiff（14 個）
--active-only-regex '^SPSA_(ASP_|TT_CUTOFF_|EVAL_DIFF_)'
```

## 探索定数と既定値

式の減算を負の係数の加算で表す項目は YaneuraOu と符号が逆です。たとえば `SPSA_NMP_MARGIN_OFFSET` は マージンの基礎項 `mult × depth + offset` の負の offset です。これに improving 時の加算と、同じ ply での null move の fail-high 回数に応じた加算が入ります。

### 優先度 1: LMR（Late Move Reductions）

探索木の形を最も大きく変えます。`--active-only-regex '^SPSA_LMR_'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| LMR | `SPSA_LMR_TABLE_COEFF` | 2809 | reductions テーブル係数 (ln スケール) |
| LMR | `SPSA_LMR_DELTA_SCALE` | 757 | delta による reduction 調整 |
| LMR | `SPSA_LMR_NON_IMPROVING_MULT` | 218 | non-improving 時の追加 reduction |
| LMR | `SPSA_LMR_NON_IMPROVING_DIV` | 512 | non-improving 除算 |
| LMR | `SPSA_LMR_BASE_OFFSET` | 1200 | reduction ベースオフセット |
| LMR | `SPSA_LMR_TTPV_ADD` | 946 | TT-PV ノード補正 |
| LMR | `SPSA_LMR_STEP16_BASE_ADD` | 843 | Step16 ベース加算 |
| LMR | `SPSA_LMR_STEP16_MOVE_COUNT_MUL` | 66 | 局面内の着手順にこの係数を掛け、縮約判定値 `r` から引く |
| LMR | `SPSA_LMR_STEP16_CORRECTION_DIV` | 30450 | correction value 除算 |
| LMR | `SPSA_LMR_STEP16_CUT_NODE_ADD` | 3094 | cut node 加算 |
| LMR | `SPSA_LMR_STEP16_CUT_NODE_NO_TT_ADD` | 1056 | cut node で TT 手がないときに縮約判定値 `r` に加算 |
| LMR | `SPSA_LMR_STEP16_TT_CAPTURE_ADD` | 1415 | TT capture 加算 |
| LMR | `SPSA_LMR_STEP16_CUTOFF_COUNT_ADD` | 1051 | cutoff count 加算 |
| LMR | `SPSA_LMR_STEP16_CUTOFF_COUNT_ALL_NODE_ADD` | 814 | all-node cutoff count 加算 |
| LMR | `SPSA_LMR_STEP16_TTPV_SUB_BASE` | 2618 | TT-PV 減算ベース |
| LMR | `SPSA_LMR_STEP16_TTPV_SUB_PV_NODE` | 991 | PV node 減算 |
| LMR | `SPSA_LMR_STEP16_TTPV_SUB_TT_VALUE` | 903 | TT value 減算 |
| LMR | `SPSA_LMR_STEP16_TTPV_SUB_TT_DEPTH` | 978 | TT depth 減算 |
| LMR | `SPSA_LMR_STEP16_TTPV_SUB_CUT_NODE` | 1051 | cut node 減算 |
| LMR | `SPSA_LMR_STEP16_TT_MOVE_PENALTY` | 2018 | TT move penalty |
| LMR | `SPSA_LMR_STEP16_CAPTURE_STAT_SCALE_NUM` | 803 | capture stat スケール |
| LMR | `SPSA_LMR_STEP16_STAT_SCORE_SCALE_NUM` | 794 | stat score スケール |
| LMR | `SPSA_LMR_RESEARCH_DEEPER_BASE` | 43 | re-search deeper 基準 |
| LMR | `SPSA_LMR_RESEARCH_DEEPER_DEPTH_MUL` | 2 | re-search deeper depth 係数 |
| LMR | `SPSA_LMR_RESEARCH_SHALLOWER_THRESHOLD` | 9 | re-search shallower 閾値 |

### 優先度 1: Futility / Razoring / NMP

枝刈りの閾値。`--active-only-regex '^SPSA_(FUTILITY|RAZORING|NMP)_'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| FUTILITY | `SPSA_FUTILITY_MARGIN_BASE` | 91 | futility margin 基準値 |
| FUTILITY | `SPSA_FUTILITY_MARGIN_TT_BONUS` | 21 | TT 非ヒット時に基準係数から引く値 |
| FUTILITY | `SPSA_FUTILITY_IMPROVING_SCALE` | 2094 | improving 時の調整 (`/1024` 適用) |
| FUTILITY | `SPSA_FUTILITY_OPP_WORSENING_SCALE` | 1324 | 相手悪化時の調整 (`/4096` 適用) |
| FUTILITY | `SPSA_FUTILITY_CORRECTION_DIV` | 158105 | correction value 除算 |
| RAZORING | `SPSA_RAZORING_BASE` | 514 | razoring 閾値ベース |
| RAZORING | `SPSA_RAZORING_DEPTH2` | 294 | razoring のマージン計算で深さの二乗に掛ける係数 |
| NMP | `SPSA_NMP_MARGIN_DEPTH_MULT` | 18 | NMP margin depth 係数 |
| NMP | `SPSA_NMP_MARGIN_OFFSET` | -390 | NMP マージンの基礎項 `mult × depth + offset` の offset |
| NMP | `SPSA_NMP_MARGIN_IMPROVING_BONUS` | 50 | improving 時の追加 |
| NMP | `SPSA_NMP_REDUCTION_BASE` | 7 | NMP reduction ベース |
| NMP | `SPSA_NMP_REDUCTION_DEPTH_DIV` | 3 | NMP reduction depth 除算 |
| NMP | `SPSA_NMP_VERIFICATION_DEPTH` | 16 | NMP verification depth |
| NMP | `SPSA_NMP_MIN_PLY_NUM` | 3 | NMP 最小 ply 分子 |
| NMP | `SPSA_NMP_MIN_PLY_DEN` | 4 | NMP 最小 ply 分母 |

### 優先度 2: Correction / History 初期値

評価補正と履歴テーブル。`--active-only-regex '^SPSA_CORR'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| CORR | `SPSA_CORR_PCV_WEIGHT` | 13806 | pawn correction weight |
| CORR | `SPSA_CORR_MICV_WEIGHT` | 9512 | minor piece correction weight |
| CORR | `SPSA_CORR_NONPAWN_WEIGHT` | 11615 | non-pawn correction weight |
| CORR | `SPSA_CORR_CNT_WEIGHT` | 7885 | continuation correction (ss-2, ss-4) weight |
| CORR | `SPSA_CORR_CNT_SS6_WEIGHT` | 6307 | continuation correction (ss-6) weight |
| CORR | `SPSA_CORR_CNT_NO_MOVE` | 80695 | 前の手が無いとき continuation 項全体の代わりに足す定数 |
| CORR | `SPSA_CORR_HIST_NONPAWN` | 186 | correction history non-pawn 更新係数 |
| CORR | `SPSA_CORR_HIST_MINOR` | 150 | correction history minor piece 更新係数 |
| CORR | `SPSA_CORR_HIST_CONT_SS2` | 130 | correction history cont (ss-2) 更新係数 |
| CORR | `SPSA_CORR_HIST_CONT_SS4` | 70 | correction history cont (ss-4) 更新係数 |
| CORR | `SPSA_CORR_HIST_CONT_SS6` | 35 | correction history cont (ss-6) 更新係数 |

`SPSA_CORR_CNT_SS6_WEIGHT=0`・`SPSA_CORR_HIST_CONT_SS6=0`・`SPSA_CORR_CNT_NO_MOVE=8×SPSA_CORR_CNT_WEIGHT` にすると、
(ss-6) を使わず、前の手が無いときは `8 × cnt` を足す式になります。

History 初期値。`--active-only-regex '^SPSA_(MAIN|CAPTURE|CONT|PAWN|LOW_PLY)_HIST_INIT'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| HIST_INIT | `SPSA_MAIN_HIST_INIT` | 68 | main history 初期値 |
| HIST_INIT | `SPSA_CAPTURE_HIST_INIT` | -689 | capture history 初期値 |
| HIST_INIT | `SPSA_CONT_HIST_INIT` | -529 | continuation history 初期値 |
| HIST_INIT | `SPSA_PAWN_HIST_INIT` | -1238 | pawn history 初期値 |
| HIST_INIT | `SPSA_LOW_PLY_HIST_INIT` | 97 | low ply history 初期値 |

### 優先度 2: Step 14 枝刈り

手単位の枝刈り判定。`--active-only-regex '^SPSA_S14_'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| S14 | `SPSA_S14_FUT_BASE` | 231 | capture futility ベース |
| S14 | `SPSA_S14_FUT_LMR_MULT` | 211 | capture futility LMR depth 係数 |
| S14 | `SPSA_S14_FUT_CAPT_HIST` | 130 | capture futility history スケール |
| S14 | `SPSA_S14_CONT_HIST_THRESH` | -4312 | continuation history 枝刈り閾値 |
| S14 | `SPSA_S14_MAIN_HIST_NUM` | 76 | main history 加算分子 |
| S14 | `SPSA_S14_MAIN_HIST_DEN` | 32 | main history 加算分母 |
| S14 | `SPSA_S14_LMR_HIST_DIV` | 3220 | LMR depth history 除算 |
| S14 | `SPSA_S14_QFUT_BASE` | 47 | quiet futility ベース |
| S14 | `SPSA_S14_QFUT_NO_BEST` | 171 | quiet futility (best move なし) 加算 |
| S14 | `SPSA_S14_QFUT_LMR_MULT` | 134 | quiet futility LMR depth 係数 |
| S14 | `SPSA_S14_QFUT_EVAL_ALPHA` | 90 | quiet futility eval > alpha 加算 |
| S14 | `SPSA_S14_SEE_MULT` | -27 | SEE 枝刈り閾値係数 |

### 優先度 3: Singular Extension

`--active-only-regex '^SPSA_SINGULAR_'`

rshogi 式は `+` に統一しているため、YaneuraOu 式の `-X *` は rshogi 側で負値パラメータとして格納されます（例: `_NON_TT_CAPTURE = -212`）。

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| SINGULAR | `SPSA_SINGULAR_MIN_DEPTH_BASE` | 6 | SE 最小 depth ベース |
| SINGULAR | `SPSA_SINGULAR_MIN_DEPTH_TT_PV_ADD` | 1 | TT-PV 時の追加 |
| SINGULAR | `SPSA_SINGULAR_TT_DEPTH_MARGIN` | 3 | TT depth マージン |
| SINGULAR | `SPSA_SINGULAR_BETA_MARGIN_BASE` | 56 | beta margin ベース |
| SINGULAR | `SPSA_SINGULAR_BETA_MARGIN_TT_PV_NON_PV_ADD` | 81 | TT-PV かつ non-PV 時の追加 |
| SINGULAR | `SPSA_SINGULAR_BETA_MARGIN_DIV` | 60 | beta margin depth 除算 |
| SINGULAR | `SPSA_SINGULAR_DEPTH_DIV` | 2 | SE search depth 除算 |
| SINGULAR | `SPSA_SINGULAR_DOUBLE_MARGIN_BASE` | -4 | double ext margin ベース |
| SINGULAR | `SPSA_SINGULAR_DOUBLE_MARGIN_PV_NODE` | 198 | PV node 追加 |
| SINGULAR | `SPSA_SINGULAR_DOUBLE_MARGIN_NON_TT_CAPTURE` | -212 | non-TT capture 追加 (YaneuraOu `-212 *`) |
| SINGULAR | `SPSA_SINGULAR_CORR_VAL_ADJ_DIV` | 229958 | correction value 調整除算 |
| SINGULAR | `SPSA_SINGULAR_DOUBLE_MARGIN_TT_MOVE_HIST_MULT` | -921 | TT move history 係数 (YaneuraOu `-921 *`) |
| SINGULAR | `SPSA_SINGULAR_DOUBLE_MARGIN_TT_MOVE_HIST_DIV` | 127649 | TT move history 除算 |
| SINGULAR | `SPSA_SINGULAR_DOUBLE_MARGIN_LATE_PLY_PENALTY` | 45 | late ply ペナルティ |
| SINGULAR | `SPSA_SINGULAR_TRIPLE_MARGIN_BASE` | 76 | triple ext margin ベース |
| SINGULAR | `SPSA_SINGULAR_TRIPLE_MARGIN_PV_NODE` | 308 | PV node 追加 |
| SINGULAR | `SPSA_SINGULAR_TRIPLE_MARGIN_NON_TT_CAPTURE` | -250 | non-TT capture 追加 (YaneuraOu `-250 *`) |
| SINGULAR | `SPSA_SINGULAR_TRIPLE_MARGIN_TT_PV` | 92 | TT-PV 追加 |
| SINGULAR | `SPSA_SINGULAR_TRIPLE_MARGIN_LATE_PLY_PENALTY` | 52 | late ply ペナルティ |
| SINGULAR | `SPSA_SINGULAR_NEGATIVE_EXTENSION_TT_FAIL_HIGH` | -3 | TT fail-high 時の負延長 |
| SINGULAR | `SPSA_SINGULAR_NEGATIVE_EXTENSION_CUT_NODE` | -2 | cut node 時の負延長 |

### 優先度 3: Aspiration Window / Step 18 / TT cutoff / evalDiff

`--active-only-regex '^SPSA_(ASP|S18|TT_CUTOFF|EVAL_DIFF|SMALL_PROBCUT)_'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| ASP | `SPSA_ASP_DELTA_BASE` | 5 | aspiration delta 初期値 |
| ASP | `SPSA_ASP_MEAN_SQ_DIV` | 9000 | mean squared score 除算 |
| S18 | `SPSA_S18_NO_TT_ADD` | 1118 | TT 手がないときに縮約判定値 `r` に加算 |
| S18 | `SPSA_S18_R_THRESH1` | 3212 | full depth 閾値 1 |
| S18 | `SPSA_S18_R_THRESH2` | 4784 | full depth 閾値 2 |
| TT_CUTOFF | `SPSA_TT_CUTOFF_CONT_PENALTY` | -2142 | TT cutoff continuation history penalty |
| TT_CUTOFF | `SPSA_TT_CUTOFF_QUIET_BONUS_DEPTH_MULT` | 130 | TT cutoff quiet bonus depth 係数 |
| TT_CUTOFF | `SPSA_TT_CUTOFF_QUIET_BONUS_OFFSET` | -71 | TT cutoff quiet bonus オフセット |
| TT_CUTOFF | `SPSA_TT_CUTOFF_QUIET_BONUS_MAX` | 1043 | TT cutoff quiet bonus 上限 |
| SMALL_PROBCUT | `SPSA_SMALL_PROBCUT_BETA_MARGIN` | 418 | small ProbCut beta margin |
| EVAL_DIFF | `SPSA_EVAL_DIFF_CLAMP_MIN` | -200 | evalDiff clamp 下限 |
| EVAL_DIFF | `SPSA_EVAL_DIFF_CLAMP_MAX` | 156 | evalDiff clamp 上限 |
| EVAL_DIFF | `SPSA_EVAL_DIFF_OFFSET` | 58 | evalDiff オフセット |
| EVAL_DIFF | `SPSA_EVAL_DIFF_MAIN_HIST` | 9 | evalDiff main history 係数 |
| EVAL_DIFF | `SPSA_EVAL_DIFF_PAWN_HIST` | 13 | evalDiff pawn history 係数 |

### 優先度 3: History 更新 / ProbCut / QSearch / その他

`--active-only-regex '^SPSA_(STAT_|PROBCUT|QS_|IIR|DRAW_JITTER)'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| STAT | `SPSA_STAT_BONUS_DEPTH_MULT` | 121 | stat bonus depth 係数 |
| STAT | `SPSA_STAT_BONUS_OFFSET` | -77 | stat bonus オフセット |
| STAT | `SPSA_STAT_BONUS_MAX` | 1633 | stat bonus 上限 |
| STAT | `SPSA_STAT_BONUS_TT_BONUS` | 375 | TT move bonus |
| STAT | `SPSA_STAT_MALUS_DEPTH_MULT` | 825 | stat malus depth 係数 |
| STAT | `SPSA_STAT_MALUS_OFFSET` | -196 | stat malus オフセット |
| STAT | `SPSA_STAT_MALUS_MAX` | 2159 | stat malus 上限 |
| STAT | `SPSA_STAT_MALUS_MOVE_COUNT_MULT` | 16 | stat malus move count 係数 |
| PROBCUT | `SPSA_PROBCUT_BETA_MARGIN` | 224 | ProbCut beta margin |
| PROBCUT | `SPSA_PROBCUT_IMPROVING_SUB` | 64 | improving 時の減算 |
| PROBCUT | `SPSA_PROBCUT_DYNAMIC_DIV` | 306 | 動的縮約量の除数 |
| PROBCUT | `SPSA_PROBCUT_DEPTH_BASE` | 5 | 基礎縮約量 |
| QS | `SPSA_QS_FUTILITY_BASE` | 352 | 静止探索 futility ベース |
| IIR | `SPSA_IIR_SHALLOW` | 3 | `depth < SPSA_IIR_DEPTH_BOUNDARY` のときの `prior_reduction` の閾値 |
| IIR | `SPSA_IIR_DEEP` | 3 | `depth >= SPSA_IIR_DEPTH_BOUNDARY` のときの `prior_reduction` の閾値 |
| IIR | `SPSA_IIR_DEPTH_BOUNDARY` | 10 | `prior_reduction` の閾値を切り替える探索深さ |
| IIR | `SPSA_IIR_EVAL_SUM` | 173 | IIR eval sum 閾値 |
| DRAW | `SPSA_DRAW_JITTER_MASK` | 2 | 引き分けスコア揺らぎマスク |
| DRAW | `SPSA_DRAW_JITTER_OFFSET` | -1 | 引き分けスコア揺らぎオフセット |

ProbCut の探索深さは `clamp(depth - BASE - (static_eval - beta) / max(DIV, 1), 0, depth)` です。`BASE` は `SPSA_PROBCUT_DEPTH_BASE`、`DIV` は `SPSA_PROBCUT_DYNAMIC_DIV` です。静的評価値と β の差を整数除算して動的縮約量を求めます。

### 優先度 3: History 詳細（Continuation / Pawn / Prior / TT move）

パラメータ数が多いが個別の影響は小さいです。
`--active-only-regex '^SPSA_(CONT_HISTORY|LOW_PLY|PAWN_HISTORY|FAIL_HIGH|UPDATE_ALL|PRIOR|TT_MOVE)_'`

| グループ | USI 名 | 既定値 | 説明 |
|---|---|---|---|
| LOW_PLY | `SPSA_LOW_PLY_HISTORY_MULTIPLIER` | 761 | low ply history 乗算 |
| LOW_PLY | `SPSA_LOW_PLY_HISTORY_OFFSET` | 0 | low ply history オフセット |
| CONT | `SPSA_CONT_HISTORY_MULTIPLIER` | 955 | continuation history bonus 乗算 |
| CONT | `SPSA_CONT_HISTORY_NEAR_PLY_OFFSET` | 88 | continuation history 近 ply オフセット |
| CONT | `SPSA_CONT_HISTORY_WEIGHT_1`〜`6` | 1157,648,288,576,140,441 | continuation history weight (ply 1〜6) |
| FAIL_HIGH | `SPSA_FAIL_HIGH_CONT_BASE_NUM` | 1365 | fail-high cont bonus ベース |
| FAIL_HIGH | `SPSA_FAIL_HIGH_CONT_NEAR_PLY_OFFSET` | 88 | fail-high cont 近 ply オフセット |
| FAIL_HIGH | `SPSA_FAIL_HIGH_CONT_WEIGHT_1`〜`6` | 1157,648,288,576,140,441 | fail-high cont weight (ply 1〜6) |
| PAWN | `SPSA_PAWN_HISTORY_POS_MULTIPLIER` | 850 | pawn history 正方向乗算 |
| PAWN | `SPSA_PAWN_HISTORY_NEG_MULTIPLIER` | 550 | pawn history 負方向乗算 |
| UPDATE | `SPSA_UPDATE_ALL_QUIET_BONUS_SCALE_NUM` | 881 | quiet bonus スケール |
| UPDATE | `SPSA_UPDATE_ALL_QUIET_MALUS_SCALE_NUM` | 1083 | quiet malus スケール |
| UPDATE | `SPSA_UPDATE_ALL_CAPTURE_BONUS_SCALE_NUM` | 1482 | capture bonus スケール |
| UPDATE | `SPSA_UPDATE_ALL_CAPTURE_MALUS_SCALE_NUM` | 1397 | capture malus スケール |
| UPDATE | `SPSA_UPDATE_ALL_EARLY_REFUTE_PENALTY_SCALE_NUM` | 614 | early refute penalty スケール |
| PRIOR | `SPSA_PRIOR_QUIET_CM_BONUS_SCALE_BASE` | -228 | prior quiet countermove bonus ベース |
| PRIOR | `SPSA_PRIOR_QUIET_CM_PARENT_STAT_DIV` | 104 | parent stat 除算 |
| PRIOR | `SPSA_PRIOR_QUIET_CM_DEPTH_MUL` | 63 | depth 係数 |
| PRIOR | `SPSA_PRIOR_QUIET_CM_DEPTH_CAP` | 508 | 深さに比例する加算項の上限 |
| PRIOR | `SPSA_PRIOR_QUIET_CM_MOVE_COUNT_BONUS` | 184 | move count bonus |
| PRIOR | `SPSA_PRIOR_QUIET_CM_EVAL_BONUS` | 143 | eval bonus |
| PRIOR | `SPSA_PRIOR_QUIET_CM_EVAL_MARGIN` | 92 | eval margin |
| PRIOR | `SPSA_PRIOR_QUIET_CM_PARENT_EVAL_BONUS` | 149 | parent eval bonus |
| PRIOR | `SPSA_PRIOR_QUIET_CM_PARENT_EVAL_MARGIN` | 70 | parent eval margin |
| PRIOR | `SPSA_PRIOR_QUIET_CM_SCALED_DEPTH_MUL` | 144 | scaled depth 係数 |
| PRIOR | `SPSA_PRIOR_QUIET_CM_SCALED_OFFSET` | -92 | scaled offset |
| PRIOR | `SPSA_PRIOR_QUIET_CM_SCALED_CAP` | 1365 | scaled 上限 |
| PRIOR | `SPSA_PRIOR_QUIET_CM_CONT_SCALE_NUM` | 400 | cont scale |
| PRIOR | `SPSA_PRIOR_QUIET_CM_MAIN_SCALE_NUM` | 220 | main scale |
| PRIOR | `SPSA_PRIOR_QUIET_CM_PAWN_SCALE_NUM` | 1160 | pawn scale |
| TT_MOVE | `SPSA_TT_MOVE_BONUS` | 809 | TT move bonus |
| TT_MOVE | `SPSA_TT_MOVE_MALUS` | -865 | TT move malus |
| PRIOR | `SPSA_PRIOR_CAPTURE_CM_BONUS` | 964 | prior capture countermove bonus |

### その他の探索定数

次の項目も同じ方法で指定できます。

| USI 名 | 既定値 | 下限 | 上限 |
|---|---|---|---|
| `SPSA_LMR_ALL_NODE_SCALE_NUM` | 272 | 0 | 4096 |
| `SPSA_LMR_ALL_NODE_SCALE_OFFSET` | 285 | 1 | 8192 |
| `SPSA_SINGULAR_MAX_EXTENSION` | 3 | 1 | 3 |
| `SPSA_SEEK_MATE_THRESHOLD_BASE` | 32000 | 0 | 32000 |
| `SPSA_QUIET_DECAY` | 0 | 0 | 1 |
| `SPSA_QUIET_DECAY_START` | 16 | 0 | 1024 |
| `SPSA_QUIET_DECAY_END` | 24 | 1 | 1024 |
| `SPSA_OPENING_TIME_PLY` | 0 | 0 | 1000 |
| `SPSA_OPENING_TIME_RATIO` | 40 | 1 | 100 |
| `SPSA_OPENING_TIME_EVAL` | 100 | 0 | 100000 |
| `SPSA_DECLARATION_TT` | 0 | 0 | 1 |
| `SPSA_NMP_NEAR_MISS_MARGIN` | 0 | 0 | 1024 |
| `SPSA_NMP_PRIOR_FH_BONUS` | 0 | 0 | 1024 |
| `SPSA_NMP_EVAL_DIV` | 0 | 0 | 4096 |
| `SPSA_NMP_TT_BOUND` | 0 | 0 | 1 |
| `SPSA_STAT_BONUS_PARENT_STAT_NUM` | 273 | 0 | 8192 |
| `SPSA_UPDATE_ALL_QUIET_MALUS_DECAY_NUM` | 956 | 0 | 1024 |
| `SPSA_UPDATE_ALL_SEARCHED_COUNT_NUM` | 1024 | 0 | 16384 |
| `SPSA_DEPTH_LIVENESS_NODES` | 500000 | 0 | 100000000 |
| `SPSA_DEPTH_LIVENESS_RUN` | 8 | 0 | MAX_PLY − 1 |
| `SPSA_HIST_SURPRISE_DEPTH_ADD` | 0 | 0 | 4 |
| `SPSA_LMR_LATERALITY_BASE` | 0 | -4096 | 4096 |
| `SPSA_LMR_LATERALITY_MULT` | 0 | 0 | 1024 |
| `SPSA_LMR_CHAIN_MULT` | 0 | 0 | 1024 |
| `SPSA_LMR_CHAIN_CAP` | 0 | 0 | 64 |
| `SPSA_QS_SEE_MARGIN` | 78 | 0 | 1024 |
| `SPSA_QS_SEE_HIST_DIV` | 0 | 0 | 16384 |
| `SPSA_ASP_STABILITY_SUB` | 0 | 0 | 64 |
| `SPSA_ASP_STABILITY_CAP` | 0 | 0 | 64 |
| `SPSA_ASP_STABILITY_EVAL_MARGIN` | 12 | 0 | 1024 |
| `SPSA_LMP_BASE` | 3 | 0 | 64 |
| `SPSA_LMP_DEPTH_SQ_NUM` | 1024 | 0 | 8192 |
| `SPSA_MAIN_HIST_SEARCH_DECAY` | 1024 | 0 | 1024 |
| `SPSA_CORR_KGS_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_NBR_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_KING_HAND_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_KPR_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_KEY_PAIR01_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_KEY_PAIR02_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_KEY_PAIR12_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_KEY_PAIR13_WEIGHT` | 0 | 0 | 32768 |
| `SPSA_CORR_HIST_KGS` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_NBR` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_KING_HAND` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_KPR` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_KEY_PAIR01` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_KEY_PAIR02` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_KEY_PAIR12` | 0 | 0 | 1024 |
| `SPSA_CORR_HIST_KEY_PAIR13` | 0 | 0 | 1024 |

無進展手数による減衰は履歴補正前の静的評価に適用します。開始手数が終端以上の場合は無効です。

序盤の思考時間を短縮するには `SPSA_OPENING_TIME_PLY` を正の値にします。倍率は初手の値から指定手数の次の手で 100% になるよう増加し、目安時間と上限時間に掛かります。前回の評価値の絶対値が閾値以上の場合は短縮しません。閾値を 0 にすると前回の評価値による条件を省きます。

`SPSA_DECLARATION_TT=1` では、点数制での入玉宣言勝ちを置換表に記録し、再利用の際に現在の局面とルールで宣言が成立するかを確認します。

## 更新の計算

総組数を N、摂動を決めた時点で完了していた組数を k とします。`A = a_ratio × N` として、パラメータごとに次の値を求めます。

```text
c_0 = c_end × N^γ
a_0 = r_end × c_end² × (A + N)^α
c_k = c_0 / (k + 1)^γ
r_k = a_0 / (A + k + 1)^α / c_k²
θ の変化量 = mobility × r_k × c_k × 勝敗和 × flip
```

`flip` は ±1、勝敗和は plus が勝った局数から負けた局数を引いた値です。更新後は上下限に収めます。`c_end` の絶対値が `f64::EPSILON` 以下なら、更新用の `r_k` を求めず、変化量を 0 とします。摂動を決めるときとバッチを記録するときには、これらの項目でも係数を計算します。`c_end=0` では `r_k` が 0/0 になるため、`batches.jsonl` には `null` と記録します。

`k=N−1` なら `c_k=c_end` です。最終バッチが複数組なら、バッチの開始時点で `k<N−1` です。そのため、`c_end>0` かつ `γ>0` のとき、最後に使う摂動幅は終端目標より大きくなります。

### 非同期で適用を保留する条件

実行中、適用待ち、再試行待ちの組を `dispatch_k` の小さい順に並べます。0 から数えて i 番目の値を k_i、許す遅れを L とすると、すべての i で `completed_pairs + i − k_i ≤ L` となるように、新しい割り当てと結果の適用を待ちます。未確定の組は最大 L+1 組です。最古の組の結果は必ず適用できるので、それが届くと順に保留を解けます。

### 対局を始める順序と停止

batch では毎局、適用する絶対値を plus に設定して `isready`、minus に設定して `isready`、続いて plus、minus の順に `usinewgame` と `isready` を送ります。async では組ごとに設定して `isready` を送り、各局の前に plus、minus の順にそれぞれ `usinewgame` → `isready` を送り、`readyok` を待ちます。

batch の終了時は、正常終了、早期停止、致命的エラーのいずれでも仕事を渡すチャネルを閉じて待機中の worker を起こし、全 worker の終了を待ってロックを解放します。停止要求は仕事を受けた後、再起動前、各手の前に確認します。起動・初期化の最終試行が失敗すると、エンジンを破棄する前にほかの worker にも停止を通知します。再試行できる段階では全体を止めません。panic 時もメッセージの後、終了処理の前に停止を通知します。探索中の応答待ちと時間の上限は [運用手順](spsa_runbook.md#通信障害と停止) を参照してください。
