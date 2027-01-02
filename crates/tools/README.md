**日本語** | [English](README.en.md) | [简体中文](README.zh-CN.md) | [繁體中文](README.zh-TW.md)

# rshogi tools

将棋エンジンの対局評価、教師データの生成・加工、性能計測、定跡整備に使うコマンドラインツール群です。

## やりたいことから探す

| やりたいこと | 入口 |
|---|---|
| エンジンを対局で比較する | [tournament](docs/tournament.md) → [analyze_selfplay](docs/analyze_selfplay.md) |
| 棋譜を引き継いで 1 局指す | [tournament](docs/tournament.md#棋譜を引き継いで1局指す) |
| 探索定数を SPSA で調整する | [spsa](docs/spsa.md) / [運用手順](docs/spsa_runbook.md) |
| 多くの機能の有効・無効や係数の効果を対局でまとめて測る | [spsa の測定](docs/spsa.md#摂動だけを掛けて主効果を測る) / [spsa_main_effects](docs/spsa_main_effects.md) |
| 教師データを生成する | [gensfen](docs/gensfen.md) / [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| 教師データを加工・前処理・再評価する | [データ処理の選び方](docs/pack_tools.md) / [preprocess_psv](docs/preprocess_psv.md) / [rescore_psv](docs/rescore_psv.md) |
| NNUE の評価値と元の教師を混ぜて蒸留する | [psv_dual_label distill-scores](docs/psv_dual_label.md#nnue-の静的評価から蒸留用の-sidecar-を作る) |
| DL 学習用のデータを作る | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md) |
| 探索速度を測り、2 つのエンジンの探索区間を比較する | [benchmark](docs/benchmark.md) / [search_only_ab](docs/search_only_ab.md) |
| DL エンジンの推論統計を比較する | [search_only_ab](docs/search_only_ab.md#dl-エンジンを訪問数で比べる) |
| 探索結果の一致を検証する | [compare_nodes](docs/compare_nodes.md) |
| 詰将棋を解く時間を測る、作品の余詰・非限定・変同を調べる | [mate_bench](docs/mate_bench.md) |
| DL の方策・価値の一致率や学習データとの重複を調べる | [dl_accuracy](docs/dl_accuracy.md) |
| NNUE を診断・変換する | [eval_sfens](docs/eval_sfens.md) / [resize_nnue_threat](docs/resize_nnue_threat.md) / [permute_nnue_ft](docs/permute_nnue_ft.md) |
| 定跡の元値を保存して繰り返し編集する | [book_merge](docs/book_merge.md) |
| 定跡の木を探索し、循環を考慮して評価値を伝播し登録する | [book_mine tree](docs/book_mine.md#tree-台帳を共有する独立した木) |
| 同じ `priority` の木の中で、短い木を先に読む (手数は serve を止めずに変えられる) | [book_mine tree serve --short-first](docs/book_mine.md#短い木を先に読む) |
| 長い読み 1 回で、途中のノード数での上位の手も台帳に残す | [book_mine tree serve](docs/book_mine-internals.md#読みの途中の上位の手) |
| 複数台で同じ局面の同時探索を減らす | [book_mine tree serve](docs/book_mine.md#複数台での局面予約) |
| 台帳の局面索引を複数の木で共有し、読み中の木のスナップショットと次に読む局面を出力する（`--fingerprints-by-tree` で木ごとに条件を指定し、`--memo-dir` で判定を再利用。部分登録では台帳の検査結果と条件指定時の写しも再利用。追加読みの回数のうち合流だけで終わった回数も出す） | [book_mine tree estimate --snapshot-root](docs/book_mine.md#--snapshot-root-組めた所までの木と-main-を書く) |
| 定跡の元データの点検・書き出しを行う (登録と追加では手数と手番の偶奇を検査) | [book_mine](docs/book_mine.md#元データの管理) |
| 他者の対局を定跡の main の線に当てはめ、出口ごとの勝ち・引き分け・負けをもとに、勝敗と定跡の値が食い違う出口と対局、相手の定跡が先まで続く浅い出口、出口の局面の評価値が良い対局を探す | [book_mine master game-exits](docs/book_mine.md#master-game-exits-他者の対局を-main-の線に当てた出口) |
| 定跡の本線を辿り、循環の打開手を探す | [book_mine master main-line](docs/book_mine.md#master-main-line-main-対-main-で定跡が切れる所) |
| 対局前に定跡オプションを確認する | [book_option_check](docs/book_option_check.md) |
| GUI やスクリプトからツールを呼ぶ | [ほかのプログラムからツールを呼ぶ](docs/job-interface.md) |
| その他のツールを探す | [目的別の全ツール一覧](docs/tools-reference.md) |

## ビルドと実行

リポジトリのルートで実行します。必要な Rust 環境は [ビルド手順](../../docs/build.md) を参照してください。以下の例は Bash / Git Bash 用で、Windows では実行ファイルに `.exe` が付きます。

```bash
cargo build --release -p tools --bin benchmark
cargo run --release -p tools --bin benchmark -- --help
```

通常は使うツールだけを `--bin` で指定します。`--bin` を省略すると、有効な feature でビルドできるバイナリをまとめてビルドします。

### 用途に応じた feature と追加設定

既定では `nnue-arch`、`dlshogi-onnx`、`kifu-player` が有効です。`kifu-player` は棋譜ビューア `kifu_player` と CSA 再生機能（`csa-replay`）を有効にします。追加設定が必要な場合だけ以下を参照してください。

| 目的 | 設定・参照先 |
|---|---|
| TUI・ONNX・CSA 再生の依存を外してビルドする | `--no-default-features --features nnue-arch`（`kifu_player`・`ek_testset`・`nyugyoku_metrics` や ONNX 系は対象外） |
| `prepack_nnue` をビルドする | `--features prepacked-nnue` |
| 探索木内の局面を静的評価値つきで採取する | `--features search-tree-sample`。詳細は [gensfen](docs/gensfen.md) を参照 |
| 1 つの NNUE 構成に絞って高速にビルドする | [単一構成でのビルド](docs/rescore_psv.md#単一構成の-build) |
| 診断ツールで既定以外の LayerStacks 寸法を読む | `--features layerstacks-<サイズ>`。寸法の対応は [NNUE 対応表](../../docs/nnue-supported-architectures.md#layerstacks) を参照 |
| LayerStacks の振り分け方式と進行度係数を指定する | [LayerStacks routing 対応表](docs/nnue-routing.md) |
| ONNX モデルの入力形式と対応ツールを確認する | [ONNX モデルの入力](docs/onnx-models.md) |

## クイックスタート

### 探索の動作確認

外部モデルなしで駒得評価の短い探索を実行します。コンソールに NPS を表示し、`benchmark_results/` に結果 JSON を保存します。

```bash
cargo run --release -p tools --bin benchmark -- \
  --internal --usi-option MaterialLevel=1 \
  --limit-type nodes --limit 10000 --tt-mb 16 --eval-hash-mb 16
```

NNUE を使った性能比較では `--nnue-file` と必要な routing を指定します。条件の揃え方は [benchmark](docs/benchmark.md) または [search_only_ab](docs/search_only_ab.md) を参照してください。

### 2 エンジンの対局と集計

評価関数などの初期設定を済ませた USI エンジンを 2 つ用意して実行します。

```bash
RUN="runs/selfplay/$(date +%Y%m%d_%H%M%S)-compare"

cargo run --release -p tools --bin tournament -- \
  --engine /path/to/candidate --engine-label candidate \
  --engine /path/to/base --engine-label base \
  --games 10 --byoyomi 1000 --threads 1 --hash-mb 256 \
  --concurrency 2 --seed 42 --out-dir "$RUN"

cargo run --release -p tools --bin analyze_selfplay -- "$RUN"
```

- `--games 10` は各方向 10 局で、先後を交換して計 20 局指します。再実行時は新しい出力先を指定してください。
- 棋力を比べるときは、1 行 1 局面の開始局面ファイルを用意して `--startpos-file` で指定してください。省略すると全局が平手初期局面になります。
- 同じバイナリで異なる評価関数を比べる例、SPRT、中断・エラー時の扱いは [tournament](docs/tournament.md) にあります。
- 対局条件に応じて、[NPS による時計補正](docs/tournament.md#機械の速さによる時計の補正---nps-scaling)、[ponder と CPU の割り当て](docs/tournament.md#相手手番の思考ponder)、[エンジンの常駐数とメモリ](docs/tournament.md#エンジンの常駐数とメモリ) も参照してください。
- 不完全な対局ログの扱いと、エンジン起動時のメモリページ種別の確認方法は [analyze_selfplay](docs/analyze_selfplay.md) を参照してください。

### 教師データの生成とシャッフル

教師データ、NNUE モデル、進行度係数はリポジトリ外の共有ディレクトリに保存します。そのディレクトリのパスを環境変数 `SHOGI_DATA` に設定し、以下の例では `$SHOGI_DATA/nnue/model.bin` をあらかじめ用意してください。

```bash
: "${SHOGI_DATA:?SHOGI_DATA を設定してください}"
RUN="$SHOGI_DATA/teachers/generated-$(date +%Y%m%d_%H%M%S)"

cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" \
  --games 100 --nodes 80000 --threads 1 --hash-mb 256 \
  --out-dir "$RUN"

cargo run --release -p tools --bin shuffle_psv -- \
  --input "$RUN/gensfen.psv" --output "$RUN/shuffled.psv" \
  --seed 42 --chunk-size 1000000
```

- `gensfen` は出力先に `gensfen.psv` と結果 JSONL を保存します。`shuffle_psv` はメモリ消費を抑えるためチャンク単位で処理します。
- 中断・再開の条件は [gensfen](docs/gensfen.md) と [shuffle_psv](docs/shuffle_psv.md) を確認してください。
- LayerStacks の進行度係数などが必要なモデルは [起動時の設定条件](docs/nnue-routing.md#起動時の設定条件) に従って指定してください。
- 学習自体は外部トレーナーで行います。NNUE の学習は [tatara](https://github.com/SH11235/tatara) を参照してください。

関連する教師データ処理は以下のドキュメントを参照してください。

| 目的 | 参照先 |
|---|---|
| MCTS 自己対局から HCPE3 教師を作る | [nnue_mcts_gensfen](docs/nnue_mcts_gensfen.md) |
| PSV の評価値を付け直す（値だけの ONNX にも対応） | [rescore_psv](docs/rescore_psv.md) |
| 入玉局面を抽出し、評価値を差し替える | [psv_entered](docs/psv_entered.md) |
| PSV や HCPE3 を DL 学習用の行に変換する | [psv_to_dl_rows](docs/psv_to_dl_rows.md) / [hcpe3_to_dl_rows](docs/hcpe3_to_dl_rows.md)<br>PSV の方策付けは `--phase-timing` で各段の時間を表示。[メモリ使用量](docs/psv_to_dl_rows.md#読み始める位置とメモリ)も参照 |
| HCPE3 の方策と評価値に ONNX モデルの予測を混ぜる。詰み評価（絶対値が 30,000 以上）は保持する | [relabel_hcpe3](docs/relabel_hcpe3.md) |
| 教師データを追加する手順を確認する | [教師データの追加パイプライン](docs/training_data_pipeline.md) |

## 共通の注意

- コマンドラインツールのオプションは `cargo run --release -p tools --bin <名前> -- --help` で確認できます。追加の feature が必要なツールでは、ビルド時と同じ `--features` を指定してください。
- 共通のファイル収集処理では、読み取れないディレクトリがあるとエラーになります。
- 出力の保護・上書き・再開の仕様はツールごとに異なります。各ツールのドキュメントを確認してください。
- Floodgate の HTTPS 取得は OS の証明書ストアを使います。最小 Linux コンテナでは `ca-certificates` を用意してください。暗号処理に `ring` を使うため、ビルドには C コンパイラが必要です。CMake と NASM は不要です。

## 関連資料

- [目的別の全ツール一覧](docs/tools-reference.md) / [コマンド例集](examples/README.md)
- [HCPE の 38 バイト形式とパディング](docs/hcpe-format.md) / [LayerStacks routing と進行度係数](docs/nnue-routing.md) / [ONNX モデルの入力](docs/onnx-models.md)
- [CSA 接続クライアントの手順](../rshogi-csa-client/examples/README.md)
- CSA ログの集計と KIF 変換: [analyze_selfplay](docs/analyze_selfplay.md) / [jsonl_to_kif](docs/jsonl_to_kif.md)
- Policy/value モデルの推論・探索クレート: [rshogi-dl](../rshogi-dl/README.md) / [rshogi-dl-usi](../rshogi-dl-usi/README.md)
