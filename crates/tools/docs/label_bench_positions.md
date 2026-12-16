# label_bench_positions — 深い探索の評価値をベンチ用の局面に追加

[extract_bench_positions](extract_bench_positions.md) で抽出した局面を rshogi で深く探索し、教師モデルの精度を局面の種類ごとに測るための基準値を付けます。PSV を扱う [rescore_psv](rescore_psv.md) と違い、JSONL を直接読み書きします。

## クイックスタート

```bash
cargo build -p tools --bin label_bench_positions --release

target/release/label_bench_positions \
  --in  runs/label_bench/label_bench.jsonl \
  --out runs/label_bench/label_bench.deep.jsonl \
  --nnue "$SHOGI_DATA/nnue/bullet_v100-400.bin" \
  --fv-scale 28 \
  --ls-bucket-mode progresskpabs --ls-progress-buckets 8 \
  --ls-progress-coeff "$SHOGI_DATA/progress/progress_hao_full_cuda.e1.bin" \
  --depth 25 --nodes 500000 \
  --threads 8
```

例は bullet v100-400（LayerStacks 1536x16x32、HalfKaHmMerged、progresskpabs）で深さ 25、50 万ノードを上限にした設定です。`label_bench_nyugyoku.jsonl` も入出力を変えて別に実行します。USI で使うときと同じ FV_SCALE・振り分け方式・係数にそろえてください。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--in PATH` | 必須 | 各行に文字列の `sfen` を持つ JSONL |
| `--out PATH` | 必須 | 探索結果を加えた JSONL |
| `--nnue PATH` | 必須 | 基準値を求める NNUE モデル |
| `--fv-scale <i32>` | `0` | FV_SCALE。0 以下はヘッダから自動判定、1 以上で上書き（v100 系は 28） |
| `--ls-bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks で必須。`progresskpabs`・`progresskpabsq16`・`kingrank9`（格納数 9 限定、`--ls-progress-buckets`・`--ls-progress-coeff` は指定不可） |
| `--ls-progress-buckets <usize>` | — | `ls_bucket=` の無い LayerStacks で進行度方式を使う場合に必須。学習時の振り分け数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度方式の係数（USI の `LS_PROGRESS_COEFF`）。`ls_bucket=` の無い LayerStacks で進行度方式を使い、振り分け数が 2 以上なら必須 |
| `--depth <i32>` | `25` | 探索深さの上限（0 以下は無制限）。ノード数と同時に無制限にはできない |
| `--nodes <u64>` | `500000` | ノード数の上限（0 は無制限）。深さと先に達した方で停止 |
| `--hash-mb <usize>` | `128` | 並列に処理する局面ごとの置換表の大きさ（MiB）。毎回作るので大きくしすぎない |
| `--threads <usize>` | `0` | 局面を並列に処理するスレッド数（0 は利用可能な CPU 数） |

## モデルに合わせる

評価関数の構造に合うビルドを使います。既定の LayerStacks のサイズには `layerstacks-1536x15x32`・`layerstacks-1536x15x64`・`layerstacks-2304x15x64` が含まれます。

LayerStacks のヘッダに `ls_bucket=` があれば振り分けの指定をすべて省きます。無ければ学習時と同じ方式を指定します。進行度方式では 1 bucket のときだけ係数を省けます。両玉の相対段で選ぶ `kingrank9` では進行度の引数を指定するとエラーになります。HalfKP など LayerStacks 以外では振り分けを指定しないでください。設定の不足や競合はエラーになります。

方式ごとの条件と入力エラーの扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

係数ファイルはモデルごとに異なります。v100 系は `progress_hao_full_cuda.e1.bin`、 v96 系は `nodchip_progress_e1_f1_cuda.bin` のように学習レシピに対応します。各モデルの `eval/<dir>/README.md` を確認してください。

## 出力の読み方

入力の他の項目を保って、次の項目を書き込みます。再採点で詰みが無くなれば、元の `mate_deep` も消します。ノード制限で反復の途中で止まると、最後に完了した反復の評価値を使います。

| フィールド | 型 | 説明 |
|---|---|---|
| `eval_deep` | int | 評価値（USI cp、`eval_cp_black` と同じ規約）。詰みは生のスコア（絶対値 30000 超） |
| `mate_deep` | int（任意） | 詰みのときのみ出力。符号付き手数（正=先手が詰ます、負=先手が詰まされる） |
| `bestmove_deep` | string | 最善手（USI） |
| `pv_deep` | string[] | 読み筋（USI、ノード種別分析用） |
| `depth_deep` | int | 到達した探索深さ |
| `nodes_deep` | int | 探索ノード数（深さとノード数のどちらが上限に達したか確認に使える） |

Floodgate の `eval_cp_black` と `eval_deep` を局面の種類ごとに比較します。

## 決定性とメモリ

局面ごとに置換表・履歴・探索スタック・時間管理を初期化し、1 スレッドで探索します。他の局面や処理順に影響されず、同じ入力なら `--threads 1` と `--threads 8` で出力がビット単位で一致します。

処理中と並べ替え待ちの件数をスレッド数の約 4 倍までに抑え、入力順に書き出します。数千万件でもピークメモリはスレッド数に比例し、探索の総量は入力件数に比例します。

## 出力先の保護

入力 JSONL、NNUE モデル、指定した進行度係数と同じ実体への出力を拒否します。
同一パス、symlink、hardlink、Windows の大小文字違いを検査し、拒否時はこれらの資源を変更しません。
衝突しない既存出力は上書きされます。同時アクセスや途中失敗時の制約は
[共通の出力保護](tools-reference.md#ラベル評価ツールの出力保護)を参照してください。

## うまくいかないとき

不正な SFEN などで処理できなかった行は標準エラー出力に理由を記録して飛ばすため、出力が入力より少ないことがあります。探索がパニックになった場合は非ゼロで終了します。ビルドとモデルの設定を確かめてください。中断時も非ゼロで終わり、入力順に書けた分だけが残ります。
