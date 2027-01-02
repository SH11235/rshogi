# Changelog

リリースごとの主要変更点と移行手順をまとめる。詳細は各 PR / runbook を参照。

GitHub Release tag は engine 全体 (USI engine + CSA server + tools + spsa) の release
marker として `vX.Y.Z` を打つ。crates.io 上の `rshogi-core` は別系列 (0.x semver) で
運用しており、library API の互換性は core のバージョンで判断する
(`crates/rshogi-core/Cargo.toml`)。

crates.io への `rshogi-core` publish は engine release とは独立して行う。前回 publish 以降の
core 変更を公開する PR では `crates/rshogi-core/Cargo.toml` のバージョンを必ず bump し、
その PR の merge commit から publish する。`vX.Y.Z` タグは engine 全体の release marker
専用であり、core 単独 publish のためのタグは打たない。

## Unreleased

### 評価関数

- LayerStacks-DenseConcat の固定 edition に、FT 幅 1024 の Threat なしと全幅の構成を追加した。`tools` にも同名の feature がある。

### 高速化

- Linux で、プロセス間で共有する NNUE の重みを 2 MiB ページに載せるようにした。共有メモリの Huge Page が無効な設定 (`shmem_enabled` が `never`) でも効く。Linux 6.1 以降が対象で、使えない環境では従来の 4 KiB ページで動く。
- 全幅の Threat を使う固定 edition で、駒と Threat の重みがどちらも 8 bit に収まる net のとき、駒と Threat の累積値を 1 本にまとめて更新するようにした。評価値は変わらない。AVX2 / AVX-512 の x86-64 build が対象。
- 上の構成で累積値を作り直すとき、利きの列挙を両視点で 1 回にまとめた。
- DenseConcat の L1 より後ろの計算を、AVX-512 の build でもレジスタ上で続けて行うようにした。評価値は変わらない。
- 既定の universal edition で、LayerStacks の net の評価を速くした。Threat の累積値を駒とは独立に更新し、作り直すときは行をまとめて足す。L1・L2・出力層の積和は複数の行で入力のロードを共有する。評価値は変わらない。
- universal edition の探索で、net が使わない盤面の利き数の表を更新しないようにした。
- Linux で、探索の履歴表 (1 スレッドあたり約 60 MB と、スレッド間で共有する約 40 MB) に 2 MiB ページを要求するようにした。Transparent Huge Pages が `madvise` か `always` の環境で効く。

### USI エンジン

- `rshogi-dl-usi` に、推論 1 回の入力行数を制限する `MaxBatchRows` を追加した。先読みを含み、穴埋めは除く。既定の 0 では制限しない。`DNN_Batch_Size > 1` のときは、入力行数ごとの推論回数を `info string nn_batch_rows` で表示する。
- `rshogi-dl-usi` の `TensorRTGraph=true` では、行数を固定した専用エンジンを別のディレクトリに保存する。以前のキャッシュは CUDA Graph 用には再利用されず、初回に作り直す。
- 探索木の局面の書き出し (`search-tree-sample` feature) で、1 回の `go` で保持できる標本の上限を 65,536 から 524,288 局面に上げた。書き出すファイルは 256 MiB に達するたびに閉じ、新しいファイルに移る。長く動くプロセスでも、閉じたファイルから順に転送して消せる。
- 探索木の局面の書き出しと `gensfen --tree-sample-out` で、PSV の評価値の欄に採取時の静的評価値 (手番側から見た内部の値) を書くようにした。これまでは 0 だった。0 は値なしを表すので、ちょうど 0 の局面は 1 と書く。
- 入玉宣言探索を追加した。`go declaration` で、手番側が相手のどの応手に対しても宣言勝ちか詰みにできるかを調べ、証明できた手順を返す。`GameDeclarationThreads` でスレッドを割り当てると、通常対局の宣言が近い局面でも並行して探し、証明できた手を指す。既定は 0 (使わない)。`DeclarationEvalFile` で宣言探索だけが使う評価関数を指定できる。crate `rshogi-core` では `declaration::DeclarationSearch` から使える。
- `go mate` の時間を読めなかったときの警告を `invalid time '...'` に変えた。

### CSA サーバー

- Workers 版の `GET /api/v1/games/search` が、総件数を検索のたびに数え直さず、条件ごとに D1 に覚えるようにした。対局の追加・削除か、検索の条件に使う列の変更があると忘れる。新しい順のページを引くとき、条件に合う対局を全部は読まなくなり、D1 の読み取り行数が減る。次のページの有無を `has_next` で返す。対局者名の部分一致は、D1 の `LIKE` の長さの制限を受けなくなり、日本語の長い名前でも失敗しない。D1 の migration `0008_search_name_counts.sql` と `0009_search_totals.sql` を Worker より先に適用する。

### ツール

- `book_merge` で、元の定跡が反転した局面 (盤を 180 度回して先後を入れ替えた局面) を両方の向きで収録しているとき、両方に足した手を、それぞれの向きの局面に重ねるようにした。以前は先に足した向きにまとめ、もう片方の局面には手も値も入らなかった。crate `rshogi-book-file` では、`Layer::add` と `Layer::find_either` が元の定跡を受け取り、`Layer::read_db` に代わる `layer::read_db` が局面をファイルの順に返す。使われていない `Layer::remove` は削除した。
- `book_merge` で、`.db` に評価値の書かれていない手 (列が無いか、`none` のように整数でない手) を 0 として計算したとき、その数を表示するようにした。計算は変わらない。書き出しでは、行き先が定跡にある手の評価値が 0 に決まったときも、その 0 を書くようにした (以前は評価値の無いまま残した)。crate `rshogi-book-file` では、値が書かれているかを `Row::scored` で、0 として計算した手の数を `Summary::unscored` と `Sample::unscored` で返す。`Preview::values` は、値と、値があるかの組を持つ。
- `book_merge` と crate `rshogi-book-file` で、最後の行が評価値の符号で終わっている `.db` を、途中で切れたファイルとしてエラーにするようにした。以前は評価値 0 の手として読んでいた。
- `.db` の手の行の応手・評価値・深さ・回数を読むとき、`#` で始まる列から後ろをコメントとして読み飛ばすようにした (エンジンの定跡の読み込みと、`book_merge`、crate `rshogi-book-file`)。`book_merge` で評価値や深さを書き換えるときも、コメントはそのまま残す。以前は `#` も 1 つの列に数え、評価値や深さの列にあると数字に置き換えた。
- `book_mine` の受付の行の `opts` に `settle_ignore_merged` を追加した。真にすると、既存の局面への合流だけで終わった伸ばし直しを `settle_rounds` に数えない。数えない回も含めて 499 回で止まる。この項目を知らない古い serve は行を拒否するので、すべての台の一式を入れ替えてから付ける。合流だけで終わった回数は、この指定によらず `registration_status.json` と `tree estimate` の `settle_rounds_merged` に出す。
- `book_mine tree serve --short-first <手数>` (既定は無効) で、同じ `priority` の木の間では、伸ばし直しが無く (`settle_rounds` が 0) `depth + extend` が指定以下の木を、受付順によらず先に読む。`priority` の違う木の順・木の定義・読みの条件は変わらない。手数は `<state>/short-first` に整数を置くと serve を止めずに変えられ、ファイルがある間は引数より優先する。使っている手数は `progress.json` の `short_first` に出る。
- `book_mine tree serve` で、上限が 1 億ノードより大きい読みの台帳の行に、途中の 1 億・3 億・5 億・10 億・30 億・50 億ノードでの上位の手を残すようにした (`reading.milestones`)。木の値には使わない。上限が 1 億ノード以下の読みの行は変わらない。

## v1.18.0 — 2026-12-27

探索の高速化を中心としたリリース。探索アルゴリズムを保ったまま、1 局面あたりの計算量を削減した。盤面更新、指し手生成と並べ替え、1 手詰め、NNUE の差分更新と順伝播を高速化し、探索係数をコンパイル時の定数にするビルドを追加した。あわせて、詰将棋作品の検証機能、大きな定跡ファイルを部分的に読み込むツール、重複を除いた Threat 特徴モデルへの対応も含む。crates.io には `rshogi-core` 0.11.0 を公開する。v1.14.0〜v1.17.0 で公開を見送った core の変更もこれに含まれる。

詳細は各 PR を参照。

### 高速化

以下の NPS は、特に断りのない限り Zen 5 の CPU (#1932 以降は Ryzen 9 9955HX)・1 スレッドで、各変更の導入直前の版と比較した値。計測時期や条件が異なるため、合算しても v1.17.0 からの伸びにはならない。固定深さで比較した局面では、ノード数・最善手・評価値が変更前と一致した。検証した条件は各 PR を参照。

- 着手・王手判定・合法性検査で重複していた計算を削減した (#1924)。関数配置を変えた 3 通りのビルドで +0.6〜1.1%。
- 指し手生成・静的駒交換・並べ替え・指し手ループにおける重複計算と予測しにくい分岐を削減した (#1927)。AVX-512 の 3 通りのビルドで +2.3〜2.8%。
- LayerStacks の Threat 差分を、重複しない 3 組に分けて列挙するようにした (#1932)。3 通りのビルドで、AVX-512 は +0.4〜3.4%、AVX2 は +0.7〜1.8%。
- 飛・角の利きを AVX-512 で 1 度に求めるようにし、129 手以上の並べ替えから quicksort を取り除いた (#1933)。
- 1 手詰めの候補を事前に絞り込み、着手後のピンや利き、指し手生成・採点にかかる計算を削減した (#1941)。AVX-512、PGO + BOLT、LayerStacks の 1 構成において、プロファイルの取得に使う局面を変えた 2 組のビルドで +8.8〜9.0%。
- AVX-512 なしの AVX2 ビルドで、LayerStacks-DenseConcat の順伝播を高速化した (#1946)。FT 1536 のモデルで、PGO + BOLT のプロファイルの取得に使う局面を変えた 2 組のビルドを比較した。Threat が部分幅のモデルでは、FT 出力の変換と L1 の融合で +1.8〜2.0%、L1 より後の計算の高速化で +1.1〜1.3%。Threat が全幅のモデルでは、両方の変更を合わせて +1.7〜1.8%。
- AVX-512 なしの AVX2 ビルドで、L1 の出力が 16、L2 の出力が 32 または 64 の固定次元の LayerStacks (FT 1536・2304・3072 など) にも同じ計算を適用した (#1948)。評価値は変わらない。NPS は計測していない。
- cargo feature `fixed-search-params` を追加した (既定では無効)。`RSHOGI_EMBED_SPSA_PARAMS` で指定したファイルの探索係数を、コンパイル時の定数にする。ファイルを指定しないとビルドに失敗する。同じ値であれば探索結果は変わらず、1 スレッドの NPS が約 3% 向上した (AVX-512、PGO + BOLT の 1 構成での計測)。起動後は係数を変更できず、異なる値が指定されても適用せずに通知するため、探索係数の調整には使えない。評価関数の重みを補正する `SPSA_NET_*` は引き続き変更できる。詳細は `docs/build.md` を参照 (#1940)。
- Wasm の Relaxed SIMD を有効にしたビルドで、入力が 7 ビットに収まる層の内積を高速化した。固定次元・動的次元の両方に効果がある (#1936, #1937)。

### 詰将棋

- 詰将棋作品を検証できるようにした。作意とみなした手順上で、余詰・迂回・手順前後・非限定・最終手余詰・変同と、詰上りの駒余りを調べる。`mate_bench --shortest tsume --check-work <ノード数>` で完全作かどうかを判定する。指定したノード数は、王手・応手ごとに、詰みの判定や手順の復元などの各段階で使える。調べきれずに判定が確定しない場合は `undecided` を返す。変化の中の余詰と変長は検証の対象に含まれない。`rshogi-core` では、`ShortestMode::Tsume` で最短と証明した手順を `DfpnSolver::check_work` に渡す。詰み探索自体は変わらない (#1925)。

### NNUE

- LayerStacks-DenseConcat の固定 edition に、FT 幅 1024・Threat 512 の構成を追加した。FT 幅 1024 と 1536 の両方で、`ThreatProfile` が、HalfKaHmMerged では 0・4・5・6・7、HalfKaMerged では 6・7 の構成を選択できる。`tools` にも同名の feature がある (#1926)。
- Threat の利きの重複を除くモデルのうち、`ThreatProfile` が 5・6・7 のものを読み込めるようにした。モデルと同じ profile の固定 edition が必要。選び方は `docs/build.md` の「LayerStacks-DenseConcat」を参照 (#1926)。
- 実行時に次元を決定する LayerStacks の読み込みで、Threat の除外規則を選択したビルドでは profile 0 の Threat モデルを読み込みエラーとするようにした。以前は受け入れてしまい、誤った評価値を返していた (#1926)。
- ヘッダの `ThreatProfile` の ID と、Threat の重みの直前に書かれた ID が一致しないモデルは読み込みエラーとするようにした。以前は、後者がエンジン側と一致していればヘッダの不一致を検知せずに読み込んでいた (#1930)。

### USI エンジン (`rshogi-usi`)

- `USI_Hash` の上限として通知する値を 4096 MB から 33554432 MB に引き上げた。上限で値を切り詰める GUI や `engine_options.txt` でも 4 GB を超える置換表を指定できる (#1919)。
- `Stochastic_Ponder` が有効なとき、`ponderhit` 後の探索で置換表の世代を進めないようにした。先読みで書き込んだ内容が、古い探索のものとして上書きされにくくなる (#1920)。
- 探索定数の option を 3 つ追加した。`SPSA_MAIN_HIST_SEARCH_DECAY` は新たな探索の開始時に静かな手の履歴 (main history) へ掛ける係数で、1024 が等倍。先読みから続く探索や、中断した探索の再開時には掛けない。`SPSA_LMP_BASE` と `SPSA_LMP_DEPTH_SQ_NUM` は静かな手を打ち切る手数を求める式の定数。既定値では探索は変わらない (#1921)。

### ツール

- やねうら王形式の大きな定跡 (`.db`・`.ybb`) の全体を読み込まずに扱える crate `rshogi-book-file` と、並べ替え済みの `.db` または `.ybb` にテキスト定跡の手を加え、評価値を伝播し直す `book_merge` を追加した。既定では、元の定跡が伝播済みかを抜き取りで調べ、影響を受ける局面だけを解き直すか、全体を解き直すかを選ぶ。使い方は `crates/tools/docs/book_merge.md` を参照 (#1943)。
- `rescore_psv` に `--expand-links` を追加した。`--expand-output-dir` で展開した子局面と同じ順に、親の行番号・手のラベル・確率を書き出す。子局面の評価値と組み合わせることで、指し手ごとの値の教師データを作成できる。既定では無効で、出力は変わらない (#1918)。

### DL エンジン (`python/rshogi-dl`)

- 一部の層で attention を省略する `ffn_only_layers` と、持駒の token を自分と相手で別々に集約する `hand_token_pool` を追加した。どちらも既定では無効 (#1928)。
- `--execution cuda-graph` などを指定した学習で、開始・再開後の最初の 256 更新を終えた時点で、準備の 4 回を除く 252 回のうち CUDA graph で実行された更新が 126 回未満なら、警告を 1 度だけ出すようにした。学習はそのまま続く (#1938)。

### `rshogi-core` 0.11.0 / ライブラリ利用者の移行

0.10.1 から互換性のない変更が含まれるため、minor バージョンを上げた。依存の指定を `rshogi-core = "0.11"` に書き換える。互換性のない変更は次のとおり。

- `MovePicker` の公開 API を変更した。`new`・`new_evasions`・`new_probcut` から continuation history の引数を削除し、`next_move` に探索スタック (`&StackArray`) を渡すようにした。採点には `stack[ply - n].cont_hist_key` (静かな手は `n` = 1・2・3・4・6、王手回避手は `n` = 1) を参照する。`n` が `ply` より大きい場合や、参照先の `cont_hist_key` が `None` の場合は、手がないものとして扱う (#1941)。
- 使われなくなった `Position::generate_quiets` と `Position::generate_evasions_ext` を削除した。代わりに `movegen::generate_with_type` に、それぞれ `GenType::Quiets`・`GenType::Evasions` を渡す。以前の `generate_quiets` と同じ動作にするには、王手が掛かっているときは生成せずに 0 を返し、それ以外では生成前後のバッファの長さの差を返す。`generate_with_type` の戻り値は、生成後のバッファ全体の長さ (#1941)。
- `Search::set_search_tune_params` の戻り値を `()` から `bool` に変更した。探索定数を適用した場合は `true`、`fixed-search-params` が有効で、埋め込んだ値と異なる場合は `false` を返す (#1940)。
- `movegen::is_legal_with_pass` は、パス以外の手について擬似合法性も検査するようにした。外部から受け取った手を `Position::is_legal` に直接渡す場合は、先に `pseudo_legal` で確認する (#1924)。
- `LayerStackBucket` の `l2` を非公開にした。読み取りには `l2()`、書き換えには `edit_l2()` を使う (#1948)。
- 次の構造体に公開フィールドを追加した。すべてのフィールドを明示して構築または分解しているコードは変更が必要: `MateLine` (`at`、#1909)、`TimeOptions` (`nodes_per_ms`・`soft_stop_vote_pct`、#1857, #1859)、`StateInfo` (`quiet_ply`、#1882)、`SearchTuneSetResult` (`rejected`、#1940)、`SearchTuneParams` (探索定数の追加)。
- `nnue-threat` が有効なビルド (既定の `edition-universal` を含む) では、`AccumulatorLayerStacks` に非公開フィールドを追加した。構造体リテラルでは構築できないため、`new()` を使う (#1830)。

必要な Rust のバージョンを 1.92 から 1.95 に上げた。

既定の feature に、遅延評価の `use-lazy-evaluate` を加えた (#1888)。

追加した主な API と feature は次のとおり。

- 詰将棋作品を検証する `DfpnSolver::check_work` (#1925) と、`DfpnSolver::proven_at`・`DfpnSolver::set_recapturable_futile` (#1909, #1916)。
- `LimitsType` の `continues_ponder` (既定値 `false`) (#1920)。
- 盤面や適用済みの手の一覧を作らずに棋譜を検証し、適用できた手数とエラーを返す `Position::validate_moves_strict` (#1838)。
- 盤面を変えずに手数だけを設定する `Position::set_game_ply` (#1810)。
- cargo feature の `fixed-search-params` (#1940)・`threat-refresh` (#1883)・`king-features` (#1896)。LayerStacks-DenseConcat には、FT 幅 768・1024 の構成と、重複を除いた Threat の構成を追加した (#1879, #1926)。

### 開発環境

- Rust を 1.101.0 に更新した (#1935)。

## v1.17.0 — 2026-12-24

長編の詰将棋を少ないノード数で解けるようにし、詰将棋の無駄合いの数え方を広げる設定を足したリリース。あわせて、NNUE の計算の高速化 (Wasm・AVX2・AVX-512)、探索木の局面の書き出し、他者の対局から定跡の出口を調べるツール、自作 DL の学習の選択肢を含む。crates.io の `rshogi-core` は今回公開していない (0.10.1 のまま)。

詳細は各 PR を参照。

### 詰み探索・詰将棋

- 最短手順モード (`MateShortest` の `Tsume`) で、長編を解くノード数を減らした。求める手数は、下の表の全題で変わらない (#1910, #1911)。1 スレッドのノード数は v1.16.0 と比べて次のとおり。

  | 対象 | v1.16.0 | v1.17.0 |
  |---|---|---|
  | 1525 手の作品 (置換表 1024 MB) | 1 億 3,475 万 | 7,945 万 (−41%) |
  | 長編 29 題 (301〜767 手、256 MB) の合計 | 3 億 5,178 万 | 3 億 1,006 万 (−12%) |
  | 11〜267 手の 162 題 (256 MB) の合計 | 3 億 7,694 万 | 3 億 6,527 万 (−3%) |

  ノード数が増える題もある。
- 閾値の延長の変更は対局用の詰み探索にも効き、そのノード数も変わる。実戦の 557 局面と難問 100 題で、結論 (詰み・不詰・判定できない) は変わらなかった (#1911)。
- 最短手順モードの `Tsume` と `Estimate` に、受け方が取り返せる合駒も、詰みが延びなければ無駄合いとする設定を足した (USI オプション `MateRecapturableFutile`、`mate_bench --recapturable-futile`)。駒打ち以外の応手が無いときは、取り返せる合駒を無駄合いにしない。有効にすると、別の合駒が無駄合いでなくなり、手数が長くなる作品もある。既定は無効で、これまでどおり取り返せる合駒をすべて数える (#1916)。
- `mate_bench` に `--stages` を足した。最短手順を求め終わるまでの段ごとのノード数と時間、推定した手順と上限内の詰みの手数を TSV に出す。`--shortest` と `--out` が必要 (#1909)。

### NNUE

- Wasm の 7 ビット入力の内積と、動的 HalfKX の内積に、通常の SIMD128 の内積命令を使うようにした (#1897, #1900)。
- 動的 HalfKX・動的 LayerStacks の全結合層を、AVX2 では入力の読み込みを 4 出力で共有し、AVX-512 VNNI では入力の幅が 128 以上で 64 の倍数の行を専用の命令で計算するようにした (#1901, #1902)。
- LayerStacks の Threat の差分更新を、AVX-512 では 1 回の走査で済ませるようにした。Threat の幅が 512 の倍数のときに使う。Zen 5 では、512 列の net に 0 の列を足した全幅 (1536 列) の net で NPS が約 2.4% 上がった。4 局面・depth 15 で、ノード数・評価値・読み筋は変更前と一致した (#1914)。
- 静的な full Threat の edition で、`king-features` を有効にするとピン駒の特徴を使うモデル (`PinnedPieces=1`) を読み込めるようにした。既定のビルドでは無効 (#1896)。

### USI エンジン (`rshogi-usi`)

- cargo feature `search-tree-sample` を `rshogi-usi` にも足した (既定では無効)。USI オプション `TreeSamplePpm`・`TreeSampleOut`・`TreeSampleSeed` で、探索木で静的評価した静かな局面を PSV に書き出す。評価値と勝敗は入らない (#1892, #1893)。

### 定跡ツール (`book_mine`)

- `master game-exits` を追加した。他者の対局 (CSA) を定跡の main の線に当て、main の無い局面 (出口) ごとに、局数・勝敗・定跡の値・対局者の評価値、出口の後に相手が定跡で指し続けたとみられる局などを並べる (#1903, #1905, #1906, #1907, #1908)。
- `tree estimate` に、重い判定の結果を実行をまたいで使い回す `--memo-dir` を足した。途中の登録状態 `registration_status.json` には、次に読む局面の一覧 `missing_positions` を足した (#1890, #1891)。
- `tree serve` に、複数の台が同じ局面を同時に読む機会を減らす局面の予約を足した。環境変数 `BOOK_TREE_RESERVATIONS` で接続先を指定したときだけ使い、予約サービスは別に用意する (#1895)。
- `tree register`・`borrow value`・`master add` で、新しく書き込む行の手数 (`ply`) を検査するようにした。空でなければ、1 以上の半角の 10 進の数字で、手番と偶奇が合う (先手番は奇数、後手番は偶数) 必要がある。これまで登録できていた入力でも、合わなければ止まる (#1904)。

### DL エンジン (`python/rshogi-dl`)

- 学習とモデルの選択肢を足した。どれも既定では無効 (#1894, #1898, #1899)。
  - 学習: 学習行の左右反転、勝率の 81 区間の分布での価値の学習
  - 入出力: value を全 token の平均から読む、policy の線形層の前の中間層、入力の畳み込み
  - モデルの構造: 駒の移動の幾何の bias、層の反復、smolgen、SwiGLU、RMSNorm、bias なしの線形層、attention 出力のゲート、入れ子のブロック

### `rshogi-core` の API

crates.io には未公開で、git の依存で使う場合に関係する。

- `MateLine` に公開フィールド `at` を足した。`MateLine` を構築するか全フィールドで分解するコードは変更が要る (#1909)。
- `DfpnSolver::proven_at` と `DfpnSolver::set_recapturable_futile` を足した (#1909, #1916)。

## v1.16.0 — 2026-12-18

既定で遅延評価を有効にし、EvalHash を既定で無効にしたリリース。あわせて、既定で無効な探索オプション、子局面の履歴表先読み、局面ごとの Threat 再計算と守りの印、NNUE 蒸留用の評価値生成を含む。crates.io の `rshogi-core` は今回公開していない (0.10.1 のまま)。

詳細は各 PR を参照。

### 既定の変更

- Cargo の既定 feature と xtask の edition ビルドで遅延評価 (`use-lazy-evaluate`) を有効にした。`UseEvalHash` の既定値を `false` にし、既定では EvalHash の領域を確保しないようにした。`UseEvalHash` を `true` にすれば従来どおり使える (#1888)。

### 探索

- 子局面が参照する歩の履歴と補正履歴を先読みするようにした。探索木は変わらない (#1887)。
- 既定で無効な探索オプションを追加した: 無進展の手数による静的評価の減衰 (`SPSA_QUIET_DECAY` など)、手数に応じて序盤の思考時間を短くする調整 (`SPSA_OPENING_TIME_PLY` など)、点数制の入玉宣言勝ちを置換表に記録するかどうかの切り替え (`SPSA_DECLARATION_TT`) (#1882, #1884, #1885)。

### NNUE

- 静的 LayerStacks に、Threat を局面ごとに再計算する `threat-refresh` feature と、利かれている駒に味方の利きがあるかを表す守りの印 (`ThreatDefended=1` のモデル) を追加した (#1883)。

### 教師データ・対局のツール

- `psv_dual_label distill-scores` を追加した。dual-label PSV の元の評価値と NNUE の評価値を勝率で重み付けして混合し、学習用の i16 sidecar に出力する (#1880)。
- `tournament` でフィッシャー方式の持ち時間を使うとき、`RoundUpToFullSecond=false` を既定で渡すようにした。明示的に指定した値が優先される (#1886)。

## v1.15.0 — 2026-12-18

探索で静的評価や置換表の値がないときの扱いを修正し、時間管理の USI オプションと、既定で無効な探索用 tunable を追加したリリース。あわせて FT 768・Threat 256 の DenseConcat の edition、外部のプログラムからツールを呼ぶための入口、定跡ツールの拡充を含む。crates.io の `rshogi-core` は今回公開していない (0.10.1 のまま)。

詳細は各 PR を参照。

### 探索

- 親子の静的評価の和で深さを減らす処理、`opponent_worsening`、静的評価の差による history の更新で、どちらかの静的評価がない (王手の局面など) ときは和を 0 として扱うようにした。また、ttPv の LMR の項 `tt_value > alpha` は、置換表に値がないときに偽になるようにした。探索木が変わる (#1855)。
- 既定で無効な tunable を追加した: null move の 4 項、history の深さ・LMR の 2 項・静止探索の SEE の余裕・aspiration の幅、将棋向けの部分キーと局面キーの組で引く補正表、根の評価値が大きい反復で詰みを狙う探索に切り替える処理 (#1847, #1851, #1860, #1862)。

### USI エンジン (`rshogi-usi`)

- `position` を送らずに `go` を送ると探索スレッドが panic していた不具合を修正し、平手の初期局面を探索するようにした (#1863)。
- 探索した局面数で持ち時間を数える `NodesTime` と、目安時間で止める判定を各スレッドの票で決める `SoftStopVotePct` を追加した。どちらも既定の 0 では従来どおり動作する (#1857, #1859)。

### NNUE

- LayerStacks の DenseConcat に FT 768・Threat 256 の edition を追加した (#1879)。
- aarch64 のプリフェッチを安定版の Rust で build できるようにした (#1865)。

### DL エンジン (`rshogi-dl-usi`・`python/rshogi-dl`)

- NN キャッシュを n 枠の集合連想にする `NNCacheWays` を追加した (既定 1 = 直接写像) (#1845)。
- HCPE3 の学習行を value のみの JSONL に変換できるようにした (#1875)。

### 定跡ツール (`book_mine`)

- `master exit-drift`・`master game-reads`・`master cross-read` を追加した (#1849, #1854, #1858)。
- `tree inventory --keep-depth0-id`、`borrow cut --keep-exits`、tree の止まりの `stop_run`、`master exit-report` の決着の連続数、main-line で循環した本線の打開手を読む木の行出力を追加した (#1864, #1866, #1869, #1870, #1871, #1877)。

### 教師データ・対局・調整のツール

- 12 のツールに、ほかのプログラムから呼ぶための入口 (`--describe-json`・`--validate-only`・状態ファイル・停止要求ファイル) を追加した (#1856, #1874)。
- `tournament` の状態ファイルに組ごとの勝敗を記録し、ponder の回収後に退役したエンジンの異常終了を見逃さないようにした (#1867, #1873)。
- `rescore_psv` と `preprocess_psv` に `--fv-scale` を追加し、進行度の bucket 数の受け付けを対局エンジンとそろえた (#1872)。
- `gensfen` にランダムムーブの SEE の下限と、乱択後の探索値による足切り (既定で無効) を、`select_disagreement_starts` に gensfen の `--startpos-file` でそのまま読み込める出力を、`psv_dual_label` に複数の評価値を勝率空間で平均する `mean-scores` を追加した (#1846, #1848, #1850)。
- `spsa` に check 型のオプションを送るための bool 型と、摂動の記録から主効果を求める `spsa_main_effects` を追加した (#1852)。

### その他

- ツールの利用者向け文書を、利用導線に沿って組み直した (#1876)。

## v1.14.0 — 2026-12-16

USI エンジンが `info string` を標準エラー出力に出していたのを標準出力へ統一し、標準エラー出力を読まない GUI の下で
連続対局が停止する問題を修正したリリース。あわせて NNUE と探索の高速化、DL エンジンの実験的オプションの追加、
定跡ツールの拡充、利用者向け文書の英語・中国語訳を含む。crates.io の `rshogi-core` は公開していない
(0.10.1 のまま)。

詳細は各 PR を参照。

### USI エンジン (`rshogi-usi`)

- `info string` を標準出力に出すようにした。標準エラー出力をパイプでつないだまま読まない GUI では、`isready` のたびに
  標準エラー出力へ出していた `info string NNUE LayerStack routing ...` でパイプが埋まり、数百〜数千局の連続対局の
  途中で `readyok` も `quit` も返さなくなっていた。オプションの警告、局面の解析エラー
  (`info string Error parsing position: ...`)、宣言勝ちと詰み検証の通知、焼き込んだ探索定数の通知も標準出力に出す。
  `warning: invalid searchmoves: ...` は `info string Warning: invalid searchmoves: ...` に変更した (#1843)。
- 標準エラー出力に残るのは、`RUST_LOG` で有効にする診断ログと、Linux で NNUE の重みを共有したときのログのみである。

### 移行が要る変更

- エンジンの標準エラー出力から `info string` の行を読んでいたスクリプトは、標準出力を読むように修正する必要がある (#1843)。

### NNUE

- LayerStacks の FT を量子化スケール 255 (`qa=255`) で量子化した net を読み込めるようにした (#1782)。
- 駒 FT の重みがすべて ±127 に収まる LayerStacks の net は、int8 で保持・加算するようにした (#1780)。
- AVX2 の LayerStacks で L1 の積和と Finny の tile 処理を軽量化し、部分幅の Threat を使う net で AVX2 のみ低速だった段を
  SIMD 化した (#1812, #1822)。
- Threat の差分更新を高速化した。評価されない局面の子が続く場合に親の累算器を更新して兄弟局面を差分更新できるようにし、
  祖先を探すときの盤面復元と、駒種から Threat クラスへの変換を軽量化した (#1826, #1827, #1829, #1830, #1831)。

### 探索

- 駒の価値 (MVV と SEE) を表引きにし、指し手の部分ソートを並び順を変えずに分岐の少ない実装へ変更した (#1825, #1832)。
- 指し手列の検証を、盤面受け渡し用の構造体を生成せずに行うようにした (#1838)。

### DL エンジン (`rshogi-dl-usi`・`python/rshogi-dl`)

- `BestMoveMode` の既定を `LowerConfidenceBound` (勝率の下側信頼限界で最終着手を選ぶ方式) に変更した (#1802, #1819)。
- 既定で無効の実験的オプションを追加した: batch の空き行を先読み局面で埋める `PrefetchRows`、子を事前確率に応じた
  タイミングで候補に加える方式と根の温度、手順前後の合流を数えるオプションとグラフ探索、読み筋上の局面と根の子を
  別スレッドの df-pn で調べるオプション、LCB のまま使える早期打ち切りと根の追いつけない手の除外
  (#1804, #1805, #1808, #1814, #1840)。
- 学習器に、既定で無効の実験的オプションを追加した: FFN の盤上 depthwise 畳み込みと学習可能な 2 次元回転位置埋め込み、
  相手の次の手・終局までの手数・終局理由の補助出力、利き・当たりと局面全体の特徴を加えた入力 `stm-tokens-v2`、
  基本形式の入力をビットパック形式で渡して ONNX の前段で展開する経路 (#1803, #1806, #1809, #1810)。
- NNUE の教師データ (PSV) を学習器で直接読み込み、value のみの学習行として混合できるようにした。学習中に PSV の行へ
  モデルの policy を付与することもできる。また、比例混合の読み出し位置を保存し、再開時の読み飛ばしを省くようにした
  (#1778, #1800, #1816)。
- 合法手の policy の softmax 計算で、分母の加算を `f64` で行うようにした (#1792)。

### 定跡ツール (`book_mine`)

- 先手番・後手番を 1 つのグラフで解く `--with-bench` / `--with-joins` を追加し、評価値のある手はその値に基づいて
  main・alt・bench を決めるようにした (#1781, #1807, #1815)。
- `exit-report --own-alts`、`tree estimate --snapshot-root`、構築中の木のスナップショット登録、台帳の範囲および除外行の
  指定を追加した (#1775, #1835, #1837)。
- `master audit` における `--out-db`・`--demote-alts` の扱いを修正した (#1799, #1821, #1823)。
- 書き出し (`export`・`hold-early`・`validate`・`register`・`audit`) と `tree serve` の起動を並列化し、重複計算を減らした
  (#1789, #1790, #1828, #1834)。
- 対局の定跡オプションで定跡が発動しない局面と千日手へ向かう定跡手を数える `book_option_check` を追加した (#1817)。

### 教師データ・評価のツール

- PSV の局面にモデルの policy を付与して HCPE3 へ書き出す `psv_to_hcpe3_policy` を追加した (#1798)。
- `preprocess_psv` に mask のみの出力と、動いた行の末端局面の出力を追加した (#1779)。
- `psv_dedup_partition` に、reference に含まれる局面の行を別ファイルへ出力する `--matched-output` を追加した (#1824)。
- `rescore_psv` で value のみの ONNX (policy 出力なし) を読み込めるようにした (#1587)。
- PSV の出力確定後に分割ファイルを回収するようにし、定跡設定や台帳キャッシュの失敗を表示するようにした (#1836)。

### その他

- 利用者向け文書を英語・簡体字中国語・繁体字中国語 (台湾) に翻訳した (#1793, #1797)。
- yank された `serde` 1.0.229 を 1.0.230 に更新した (#1791)。

## v1.13.0 — 2026-12-09

policy/value モデルで探索する MCTS の USI エンジン `rshogi-dl-usi` を追加したリリース。
DL水匠など dlshogi 形式の畳み込みモデルに加えて、畳み込みを使わないフル Transformer モデルでも探索できる。
Transformer モデルは同じリポジトリの学習器 (`python/rshogi-dl`) で学習して ONNX に書き出し、そのままエンジンで使える。
crates.io には `rshogi-core` 0.10.1 を公開する。

### Policy/value モデルの MCTS エンジン (`rshogi-dl-usi`)

ONNX の policy/value モデルで探索する USI エンジンを追加した。NNUE エンジン (`rshogi-usi`) とは別のバイナリで、
`--features onnx` でビルドし、ONNX Runtime の共有ライブラリを `ORT_DYLIB_PATH` で指定する。使い方とオプションの一覧は
`crates/rshogi-dl-usi/README.md` を参照。

- 読み込めるモデルは 2 種類ある。
  - フル Transformer: 盤面の 81 マス・双方の持ち駒各 7 種・手番の 96 個の token を入力とし、
    すべての層を self-attention で組んだモデル。学習器は `python/rshogi-dl` にある。
  - dlshogi 形式: DL水匠など、公開されている畳み込みモデル。
- 推論は CPU、CUDA、DirectML (Windows)、および TensorRT の FP16 で行える。TensorRT では満杯のバッチを CUDA Graph で実行でき、バッチ幅ごとにエンジンを作り分けられるほか、
  キャッシュの保存先も指定できる (#1656, #1658, #1704, #1737, #1751, #1754, #1759)。
- 複数のスレッドで 1 つの木を探索する (`UCT_Threads`) (#1734, #1747, #1750, #1758)。
- 葉での短手数の詰み探索 (`LeafMatePlies`) と、MCTS と並行して動作する根の df-pn (`RootMateSearch`) を追加した。詰みは受け方の全応手を
  対局の規則に照らして確認してから採用する (#1713, #1736, #1738, #1748, #1752)。
- 木の持ち越し、ponder および予想手を外したときの探索 (`Stochastic_Ponder`)、手数と残り時間に応じた時間配分、MultiPV、
  投了の閾値、千日手・持ち駒の優等局面・引き分けの価値の設定を追加した (#1704, #1707, #1708, #1710, #1712, #1739)。
- 木のメモリ上限 (`TreeMemoryMB`) の既定値は 0 で、この場合は物理メモリと cgroup の上限のうち小さい方の半分を使う (#1743, #1744, #1749, #1760, #1764)。
- グローバルアロケータは既定で mimalloc を使用する。ビルドには C コンパイラが必要だが、`--no-default-features --features onnx` でシステムの
  アロケータに戻せる (#1764)。
- オプションには、DL エンジンで広く使われている名前 (`DNN_Model`・`DNN_Batch_Size`・`UCT_Threads`・`C_init`・
  `C_base`・`Softmax_Temperature`・`MaxMovesToDraw` など) を使う (#1702, #1707, #1762, #1767)。

#### 同じモデルでの比較 (2026-12-08 時点)

rshogi-dl-usi と [dlshogi](https://github.com/TadaoYamaoka/DeepLearningShogi) の両者に DL水匠のモデルを読み込ませ、対局させた。

対局条件:

| 項目 | 内容 |
| --- | --- |
| GPU・OS | RTX 5090 1 枚、Windows |
| 持ち時間 | 秒読み 2 秒、ponder なし |
| 局数 | 48 局 (24 ペア、先後入れ替え)。512 手で引き分け |
| ライブラリ | 両者とも CUDA 12.9・cuDNN 9.8.0・TensorRT 10.11.0。rshogi-dl-usi は ONNX Runtime 1.24.2 |

<details>
<summary>エンジンのビルドと、既定値から変えたオプション</summary>

エンジン:

| 項目 | dlshogi | rshogi-dl-usi |
| --- | --- | --- |
| ビルド | [2026-11-29 の master](https://github.com/TadaoYamaoka/DeepLearningShogi/commit/11ef1162a736b79e7c02f9d0688d0fc2427552ce) の TensorRT 版 | [9abe39c4](https://github.com/SH11235/rshogi/commit/9abe39c4e6a084ba30a752648412d1c165f29ab5) (v1.13.0 に含まれる) を production プロファイル・`--features onnx` でビルド |
| モデル | DL水匠 | DL水匠を `python/rshogi-dl/scripts/compact_basic_onnx.py` で u8 入力に変換したもの |
| 推論 | TensorRT | TensorRT の FP16 と CUDA Graph |

既定値から変えたオプション (ここにないオプションは既定値):

| エンジン | 分類 | オプション |
| --- | --- | --- |
| dlshogi | | `UCT_Threads=4` `DNN_Batch_Size=96` `Byoyomi_Margin=100` |
| rshogi-dl-usi | 推論・並列 | `UCT_Threads=4` `DNN_Batch_Size=96` `InferenceSlots=4` `WorkerBatches=1` `TensorRT=true` `TensorRTGraph=true` `NNCacheStorage=LegalMoves` `NNCacheMiB=951` |
| rshogi-dl-usi | 探索の係数 | `C_init=144` `CpuctLogFactorMilli=1000` `CpuctLogAddOne=true` `RootHasOwnCpuct=true` `C_init_root=116` `C_base_root=25617` `RootCpuctLogFactorMilli=1000` `RootCpuctLogAddOne=true` `Softmax_Temperature=174` `FpuMode=Cumulative` `VirtualLoss=true` `OutgoingVisitStats=true` `DiscardPendingLeafCollisions=true` `ScoreFromBestMove=true` |
| rshogi-dl-usi | 詰み探索 | `LeafMatePlies=5` `RootDfpnNodesLimit=2097152` `PropagateOutcomeBounds=true` |
| rshogi-dl-usi | 木の持ち越し | `ReuseSubtree=true` `MovePathSubtreeReuse=true` |
| rshogi-dl-usi | 対局の規則・時間 | `GenerateAllLegalMoves=false` `HistoryWindowRepetition=true` `DrawValueMode=Mover` `MaxMovesToDraw=0` `Resign_Threshold=10` `Eval_Coef=756` `MoveOverhead=100` |

</details>

結果 (rshogi-dl-usi から見た値) は互角以上だった。

| 勝 | 敗 | 分 | 得点率 | Elo 差 | 95% 信頼区間 |
| --- | --- | --- | --- | --- | --- |
| 25 | 16 | 7 | 0.594 | +66 | 0〜+137 |

対局中の NPS (中央値 / 下位 10%):

| 手数 | rshogi-dl-usi | dlshogi |
| --- | --- | --- |
| 全体 | 106,714 / 90,040 | 92,098 / 86,233 |
| 60 手未満 | 117,807 / 96,283 | 95,462 / 88,588 |
| 60〜120 手 | 101,394 / 87,425 | 90,521 / 84,473 |
| 120 手以上 | 102,048 / 86,338 | 90,920 / 83,225 |

### フル Transformer モデルの学習 (`python/rshogi-dl`)

フル Transformer のモデル定義と学習器 (PyTorch) を追加した。HCPE3 または変換済みの shard から学習し、ONNX に
書き出す。CUDA Graph、融合カーネル、Muon、学習率の warmup と減衰、SWA と EMA、勾配累積、学習の再開に対応する。
使い方は `python/rshogi-dl/README.md` を参照。

### 教師データ・評価のツール

- HCPE3 の教師データを扱うツールとして、学習行への変換 (`hcpe3_to_dl_rows`)、重複とラベルの食い違いの集計
  (`hcpe3_duplicate_stats`)、評価値と勝率の尺度の当てはめ (`hcpe3_fit_eval_scale`)、ONNX モデルによる方策と評価値の
  付け直し (`relabel_hcpe3`) を追加した (#1614, #1663, #1709)。
- CPU の MCTS で自己対局して HCPE3 の教師データを生成する `nnue_mcts_gensfen` を追加した。葉の評価には NNUE または ONNX モデルを
  使い、NNUE の値から事前確率を生成できる (#1633, #1662, #1706, #1716, #1718)。
- ONNX モデルの方策の一致率を測る `dl_accuracy` と、2 つの評価の食い違いが大きい局面を抽出する
  `select_disagreement_starts` を追加した (#1705)。
- `rescore_psv`・`expand_psv_from_policy`・`book_rescore`・`yardstick_label`・`label_bench_dl`・`policy_rollout_psv` で
  フル Transformer モデルを使用でき、`rescore_psv` ではフル Transformer モデルでも TensorRT を利用できる (#1556, #1564, #1565, #1731)。
  対応表は `crates/tools/docs/onnx-models.md` を参照。
- `rescore_psv` は、外部 USI エンジンが `info string Error:` を出力した局面では値を保存しないようにした (#1568)。
- `tournament` は、エンジンが `info string Error:` を出力した対局を失敗として記録し、そのプロセスを再利用しないようにした。
  また、ワーカーの終了時にエンジンの終了状態も確認するようにした (#1557, #1559)。
- 入玉の行の score だけを差し替える `psv_entered merge-score` を追加した (#1753)。
- ネイティブの LayerStacks ツールで、ヘッダーに `ls_bucket=` を持つ net をその spec で読み込むようにした (#1745)。

### USI エンジン (`rshogi-usi`)

- Windows では、初回の `isready` で置換表と EvalHash を large pages で確保できたかどうかを `info string` で出力する。`tournament` は
  エンジン起動時の `info string` を `engine_init.jsonl` に記録し、`analyze_selfplay` がページの種類を集計する (#1746)。
- `go searchmoves` で指定した合法な不成を探索するようにした (#1566)。

### rshogi-core 0.10.1

公開 API の変更は追加のみで、互換性を壊す変更はない。

- 詰み探索に、対局の規則に基づいて枝を検証する `GameMateSolver` と `GameMateProof` を追加した (#1713, #1736, #1738)。
- 短手数の詰みを調べるための局面操作 (`do_move_for_short_mate`・`undo_move_for_mate`・`mate_1ply_with_lazy_pins` など) と、
  玉以外の駒で王手を受ける手の生成 (`generate_non_king_evasions_all`) を追加した (#1748, #1752)。
- 置換表と EvalHash で large pages を確保できなかった理由を返す `large_page_fallback_reason` を追加した (#1746)。
- 利きの差分更新を省く構成で、着手・巻き戻しの後に駒得の評価を直接呼ぶと、古い利きを参照していた問題を修正した (#1551)。
- `go searchmoves` で指定した合法な不成が、候補から漏れていた問題を修正した (#1566)。

### その他

- 日本語の指し手表記・BOD・日本語の 1 手の読み戻しをライブラリクレート `rshogi-notation` に切り出した (#1757)。
- `serde_json` を 1.0.157 に更新した (RUSTSEC-2026-0649・0650) (#1761)。

## v1.12.0 — 2026-12-05

v1.11.0 以降の、解析・探索の途中経過の API、DenseConcat の FT 幅の拡充、詰み探索の修正、定跡ツールの拡充を
中心としたリリース。crates.io の `rshogi-core` は 0.10.0 を公開する。v1.10.0・v1.11.0 で公開を見送った core の
変更もここに含む。

詳細は各 PR を参照。

### rshogi-core 0.10.0 / ライブラリ利用者の移行

0.9.1 から互換を壊す変更があるので minor を上げた。依存は `rshogi-core = "0.10"` に書き換える。
互換を壊す変更は次のとおり。

- LayerStacks の Cargo feature と edition 名のサイズを、近道 (shortcut) を除いた数え方にした。旧名は残していない
  (`layerstacks-1536x16x32` → `layerstacks-1536x15x32`、`edition-layerstacks-halfka_hm_merged-1536x16x64-none` →
  `edition-layerstacks-halfka_hm_merged-1536x15x64-none` など)。対応表は v1.11.0 の節 (#1668)。
  評価関数のファイル形式は変えていない。
- `FeatureTransformerLayerStacks` の `weights` を公開しないようにした。駒 FT の係数は `piece_weights()` /
  `piece_weight()` で読む (#1681, #1591)。
- `MAX_LAYER_STACK_BUCKETS` を 16 から 64 にし、`AccumulatorLayerStacks::psqt_accumulation` の型を
  `[[i32; MAX_LAYER_STACK_PSQT_BUCKETS]; 2]` (32) にした。`FeatureTransformerLayerStacks::psqt_biases()` の戻り値も
  `&[i32; MAX_LAYER_STACK_PSQT_BUCKETS]` (32) になり、`LayerStacks::buckets` は `Vec` から `Box<[_]>` になった
  (#1586, #1592)。
- `edition-layerstacks` に LayerStack 1024x15x64 が加わり、公開 enum の `LsNetByFt`・`LayerStacksAccStack`・
  `LayerStacksAccCache` に variant `L1024x16x64` が増えた。これらを網羅的に `match` しているコードは直す (#1651)。

追加の API は主なものだけを挙げる。

- `AnalysisSession::set_position` を足した。同じ探索器のまま解析する局面と MultiPV を替え、置換表・評価値の
  ハッシュ・履歴を残す (評価関数が替わっていたときは空にする。前の実行が panic で失敗していたときは
  `RunFailed` を返す)。近い局面を行き来する解析で、戻った局面が前に読んだ深さへ速く届く (#1697)。
- cargo feature `search-updates` を足した (既定では無効)。`Search::go_with_updates` と
  `AnalysisSession::run_with_updates` に渡したコールバックが、メインスレッドの局面数がしきい値 (既定 1000 万) を
  超えてから、段の途中の進み具合 (一定間隔) と `currmove` を受け取る。実効の MultiPV が 2 以上なら、段の途中で
  読み筋が確定するたびに、その時点で確定している読み筋を 1 本ずつ受け取る (前に送った読み筋も送り直す)。
  段の全部の読み筋は、従来どおり `on_info` に渡す (#1695)。
- `nnue::release_shared_weights_at_exit` を足した。終了の前に呼ぶと、共有メモリに置いた NNUE の重みの名前を、
  他に使うプロセスが居なければ消す (Linux のみ、他では何もしない) (#1683)。
- bucket の分け方の `BucketSpec` / `BucketSpec3` / `LayerStackBucketSpec` と `MAX_LAYER_STACK_PSQT_BUCKETS`
  (#1586, #1592)、`LimitsType::set_start_time_at` (#1641)、cargo feature `search-tree-sample` (#1576)・
  Threat の部分幅 (`threat-width-256` / `512` / `768` / `2816` / `3072`) を足した。
- LayerStacks-DenseConcat (#1671) と、v1.10.0・v1.11.0 の節に書いた NNUE・探索の変更を含む。

### 詰み探索 (df-pn)

- 無駄合い判定の入れ子でも、探索全体の再帰の深さを `MAX_DEPTH` に収める。入れ子の各段で `MAX_DEPTH` まで
  潜れたため、詰み手数の上限が無い探索で再帰が深くなり過ぎることがあった (#1727)。
- 最短手順モード (`ShortestMode::Tsume` / `All`) で、探索深さの上限で打ち切った読みに頼った手順を最短として
  返さない (#1728)。
- 作意推定 (`ShortestMode::Estimate`) の選び直しで、前の手順で詰んだ手数を子の詰み手数の上限に使わない。
  縮める試み 1 回の予算を 3 万から 10 万ノードにした (#1729)。

### NNUE

- LayerStacks-DenseConcat に FT 幅 4096 / 6144 / 8192 / 12288 の edition を足した。すべて Threat なしと全幅に
  対応し、6144 は部分幅 3072、8192 は部分幅 2816 にも対応する (#1680)。
- LayerStacks の駒 FT の i8 × 2 での持ち方をやめ、i16 に統一した (#1681)。
- 共有メモリに置いた NNUE の重みの名前を、使う側が居なくなったら消す。別の評価関数を読むたびに `/dev/shm` に
  写しが残っていた。rshogi-usi は終了時にも手放す (#1682, #1683)。

### USI エンジン

- cargo feature `search-updates` で、長い探索の途中の `currmove` と読み筋 1 本ごとの値を `info` で出す (#1695)。

### 移行が要る変更

- `book_mine tree` は、合法手が 1 つの局面を原則としてエンジンで読まずに伸ばし、木の出力に構造行を書く
  (宣言勝ちの可能性がある局面などはエンジンに委ねる)。構造行を含む出力を、この版より前の `book_mine` の
  `lines`・`register`・`inventory` で読むとエラーで止まるので、木の出力はこの版以降で読む。既存の台帳の唯一手の
  読みは使わないため、同じ台帳の `replay` でも木が伸び、値が変わることがある。条件の詳細は
  `crates/tools/docs/book_mine.md` (#1684)。

### 定跡ツール (`book_mine`)

- `tree serve --skip-gap <cp>` (既定は無効) で、短い読みで 1 位と 2 位の差が指定以上の局面は本読みを省いて
  伸ばす。詰みの値の局面と、短い読みの 1 位の値の絶対値が `stop` 以上の局面は省かない。条件の詳細は `crates/tools/docs/book_mine.md` (#1687)。
- `master audit --opp-joins` で、定跡の局面へ合流する相手の合法手を伝播に足す (#1688)。
- `master add --line` で、手順の区間から固定の行を作る (#1689)。
- `master exit-report --exclude-through` で、指定の局面を通る出口を積み荷から外す (#1690)。
- `master main-line` に、評価値つきの KIF を書き出す `--kif`・`--values-db` と、開始局面の `--start-moves` を
  足した (#1693)。
- 定跡の線を変化つきの KIF で書き出す `master kif-tree` (#1720) と、JSON で書き出す `master slice` (#1721) を足した。
- ramu-shogi の研究ノートが書き出す JSON を元データに合流させる `master app-import` と、時間で打ち切った読みの
  台帳への記録を足した (#1723)。
- `master main-changes` と、`master export` の台帳をファイルごとに先頭から指定の長さだけ読む `--journal-limit`
  を足した (#1724)。

### 評価・計測ツール

- `tournament` は既定で worker あたりのエンジン常駐数を 2 本に抑え、対局カードに応じて入れ替える。
  `--max-live-engines-per-worker 0` で全エンジンを常駐できる (#1685)。
- `jsonl_to_kif` は対局者名に tournament の対局のラベルを書き、指し手の行に手番の印を付けない (#1694)。

### 教師データツール

- `psv_entered relabel-dual` を足した。作った dual-label PSV の入玉の行の base score だけを、別のラベラーで付け直した
  値 (`rescore_psv --out-scores` の i16 の sidecar) に差し替える。行の並びと他のバイトは変えない (#1732)。

### その他

- 変わった crate とそれに依存する crate のテストだけを走らせるスクリプトを足した (#1696, #1698)。
- yank された `pin-project-lite` 0.2.17 を 0.2.19 にした (#1725)。

## v1.11.0 — 2026-11-26

LayerStacks の build 名を、近道 (shortcut) を除いた数え方にするリリース。Stockfish の後ろの層を移植した
DenseConcat も足す。crates.io の `rshogi-core` は 0.9.1 のままで、今回は公開しない。core の feature 名が
変わったので、次に公開するときは minor を上げる (0.10.0)。

詳細は各 PR を参照。

### 移行が要る変更

- LayerStacks の Cargo feature と edition / xtask preset のサイズ名で、中央の数から fc_0 の近道の 1 個を除く。
  YaneuraOu・BulletOu の表記に合わせた。旧名は残していないので、旧名を指定すると cargo / xtask が
  「feature・preset が無い」で止まる。過去の版は tag から build する。評価関数のファイル形式・読み込みは
  変えていないので、既存の NNUE ファイルはそのまま使える (#1668)。

  | 旧 | 新 |
  |---|---|
  | `1536x16x32` | `1536x15x32` |
  | `1536x32x32` | `1536x31x32` |
  | `768x16x32` / `768x8x32` | `768x15x32` / `768x7x32` |
  | `512x16x32` / `1024x16x32` / `3072x16x32` | `512x15x32` / `1024x15x32` / `3072x15x32` |
  | `1024x16x64` / `1536x16x64` / `2304x16x64` / `3072x16x64` | `1024x15x64` / `1536x15x64` / `2304x15x64` / `3072x15x64` |

  サイズ名と実寸法 (NNUE ヘッダーの l2 = 16) の対応は `docs/build.md` と `docs/nnue-supported-architectures.md`。

### NNUE

- LayerStacks-DenseConcat を足した。Stockfish の `nnue_architecture.h` の後ろの層の移植で、fc_0 と fc_1 の
  出力を全部 SqrClippedReLU と ClippedReLU にかけ、両方を連結して fc_2 に入れる。近道は fc_0 の最後の
  2 出力の差。評価関数は arch 文字列の `Head=DenseConcat,` で見分け、今までの構造は SplitSkip と呼ぶ (#1671)。
  - edition は `edition-layerstacks-dense-concat-halfka_hm_merged-2304x16x64-{none,threat,threat512,threat768}` と
    `edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-{none,threat,threat256,threat512,threat768}`。
  - DenseConcat の評価関数は専用の edition でだけ読める。汎用の build (`edition-universal`) は拒否する。
    EffectBucket、prepacked、重みの差分・SPSA は対象外。
  - 学習と書き出しは tatara v0.9.0 の `--layerstack-head dense-concat`。
  - Threat 付きの DenseConcat の評価関数を読めなかった不具合を直した (#1678)。
- Threat の部分幅: 768 と、FT 2304 の Threat の edition を足した (#1647)。768 を FT 1536x16x64 と 1024x16x64
  でも使えるようにし (#1653)、FT 1536x16x64 に 256 を足した (#1661)。新しい build 名では 1536x15x64・
  1024x15x64・2304x15x64。
- LayerStack 1024x16x64 (新しい build 名では 1024x15x64): Threat 部分幅 512 の edition を足し (#1651)、
  1536x16x64 と同じ AVX-512 VNNI の融合経路に載せた (#1659)。
- 汎用の LayerStacks の実装に AVX2 の経路を足した (#1649)。汎用と静的の両方が入った build では、LayerStacks を
  静的な実装へ振り分ける (#1650)。

### tools

- `eval_sfens` が、header の `ls_bucket=` (spec の bucket) を持つ評価関数に対応した (#1652)。
- `book_mine` の tree serve に、エンジンのスレッド数を指定する `--threads` を足した (#1657)。
- gensfen などの単一構成の build を doc で案内した (#1648)。

### CSA

- 手番のアラームを、実際の期限から予約するようにした (#1665)。
- 観戦の状態と棋譜の着手処理を整理した (#1666)。

### その他

- 定跡の読み込みの循環依存を解消した (#1664)。
- skill (verify-nnue・edition-build) の手順を足した (#1660)。

## v1.10.2 — 2026-11-23

build 時にエンジン名を変えられるようにするリリース。crates.io の `rshogi-core` は変えていない
(0.9.1 のまま、未公開の core の変更は v1.10.0 の節を参照)。

### USI エンジン

- build 時に `RSHOGI_ENGINE_NAME` を渡すと、`usi` に返すエンジン名 (`id name`) を変えられるようにした
  (既定は `RAMU`)。評価関数の大きさ違いの実行ファイルを同じ GUI に並べるときに区別するため (`docs/build.md`)。

## v1.10.1 — 2026-11-23

v1.10.0 の、SPSA の値を焼き込んだ build の扱いを変えるリリース。焼き込んだ build は探索定数を固定値として扱い、
調整用のオプションを `usi` で広告しない。`spsa` は、調整する定数が広告されていなければエラーで止まる。
crates.io の `rshogi-core` は変えていない (0.9.1 のまま、未公開の core の変更は v1.10.0 の節を参照)。

### USI エンジン

- `RSHOGI_EMBED_SPSA_PARAMS` で SPSA の値を焼き込んだ build は、探索定数を固定値として扱い、調整用の
  `SPSA_*` / `SPSA_NET_*` を `usi` で広告しないようにした (以前は焼き込んだ値を既定値として広告していた)。
  `setoption` での指定と `SPSAParamsFile` は今までどおり受け付ける。値は build 時に数値に直して埋め込み、
  `.params` のテキストは実行ファイルに残さない。値の行が 1 つも無いファイルを指定すると build が止まる。
  `engine_options.txt` での `SPSA_*` の固定も今までどおり使える。

### SPSA

- 調整する定数をエンジンが `usi` で広告していなければ、`spsa` はエラーで止まるようにした。以前は `setoption` を
  送らずに対局を続けたため、定数が変わらないまま調整が進んだように見えた。

## v1.10.0 — 2026-11-23

v1.9.0 以降の、探索の修正、NNUE の読める形式の拡充と threat 累積の高速化、定跡・教師データのツールの拡充を
中心としたリリース。探索は静止探索でも入玉宣言勝ちを判定し、調整値 (`SPSAParamsFile` や焼き込みの値) を
起動直後の最初の探索から使う。USI エンジンに任意の並行詰み探索 (`GameMateThreads`、既定 0) を足した。
crates.io の `rshogi-core` は 0.9.1 のままで、今回は公開しない (未公開の core の変更は下の節に記す)。

詳細は各 PR を参照。

### 移行が要る変更

- `ls_bucket=` を持つ LayerStacks net に `LS_BUCKET_MODE`・`LS_PROGRESS_BUCKETS`・`LS_PROGRESS_COEFF` のどれかを
  設定すると、`isready` でエラーになる。そうした net に切り替えるときは、GUI の設定や `engine_options.txt` から
  この 3 つを外す (#1586)。
- `book_mine master exit-report`: 受付の管理から書き出した写しは `--box` でなく `--queue-box` で渡す (#1638)。
  目標に届いた `tree` の出口のうち、分類 `good` は出口からの一本道が決着したものだけになり、決着しないものは
  新しい分類 `unsettled` になる。一本道は辿れる手がなくなるまで辿り、直前の手の値の絶対値が `--settle-cp`
  (既定 300) 以上か、同一局面への循環か、合法手なしで終われば決着とする。`--settle-max-plies` (既定 400) で
  打ち切ったものは決着としない。細かい扱いは `crates/tools/docs/book_mine.md` の `exit-report` の節 (#1585)。
- `book_mine` の受付の行の `opts.settle_rounds` は古い serve に拒否される。全部の台の一式を入れ替えてから
  行に付ける (#1590)。
- `policy_rollout_psv` は PSV の padding に種からの手数を書かず、常に 0 を書く。padding の bit 1 を探索木標本の
  印に使うため。以前の出力には bit 1 が立った行があり得るので、探索木標本の印として読まない (#1576)。
- `rescore_psv`・`preprocess_psv`・`expand_psv_from_policy` は、出力の padding を 0 にしなくなった。`move16` を
  そのまま出す経路は padding 全体 (dual-label の bit 0 を含む) を引き継ぎ、`move16` を書き換える経路は bit 1
  だけを残す (#1580)。

### 探索

- 静止探索でも入玉宣言勝ちを判定する。置換表に手がある局面を非 PV ノードで訪れたときや、深さが尽きて
  静止探索に入った局面で、宣言すれば勝ちの局面を見落としていた (#1639)。
- 新しく作る探索 worker と共有の履歴を、設定済みの調整値で初期化する。調整値が既定値と違うとき、起動して
  最初の探索だけ組み込みの既定値で始まっていた。スレッド数を変えたときも履歴を初期化し直す (#1637)。
- 歩以外の駒打ちの指し手の生成を AVX-512 でまとめて行う。探索木は変わらない (#1573)。

### USI エンジン

- `GameMateThreads` で、時計付きの対局の探索と並行して詰みを探せるようにした。既定値は 0 (使わない)。
  ネイティブ版のみで、`Threads=1` では起動しない。通常探索に最低 1 スレッドを残し、合計を `Threads` 内に
  収める (#1634)。
- `Stochastic_Ponder=true` で ponderhit を受けたとき、受信した時刻を持ち時間の起点にする。これまでは探索の
  やり直し (停止・join・局面の再設定) にかかった時間を消費時間に数えておらず、その分だけ時間を使いすぎていた。
  やり直しまでの時間を `info string stochastic ponderhit restart delay <ms>ms` で出す (#1641)。
- `LS_PROGRESS_BUCKETS` の上限を 64 にした (#1586, #1592)。

### NNUE

- LayerStacks の net の arch 文字列に `ls_bucket=<spec>` があれば、その分け方で bucket を選ぶ。3 軸・64 bucket
  まで読む (PSQT 付きの net は 32 bucket まで)。分け方を持たない net は今までどおり (#1586, #1592)。
- AVX-512F/BW の build で、駒 FT の重みが全て ±254 以内の偶数かつ幅が 32 の倍数の LayerStacks net は、重みを
  int8 で持つ。評価値は変わらない。compile された SIMD の経路が扱えない幅の net は読み込み時に拒否する。
  Linux の共有重みは `/dev/shm` の空きが足りなければ `local` に戻る (#1591)。
- Threat 特徴の edition を 3 つ足した: 全幅の `layerstacks-halfka_hm_merged-1536x16x64-threat`、FT の一部の幅
  (512) だけに足した net を読む `layerstacks-halfka_hm_merged-1536x16x64-threat512` と
  `layerstacks-halfka_hm_merged-1536x16x32-threat512`。全幅の net から一部の幅の net を作る道具
  `resize_nnue_threat` を足した (#1583)。
- Threat の累積を、祖先からの差分更新、tile での作り直し、変化した升だけの見直しで高速化した
  (#1538, #1560, #1612, #1613, #1616)。

### 定跡ツール (`book_mine`)

- `master game-pave` で負けた局の崩れまでを定跡につなぐ (#1513)。
- `master one-way` で、MultiPV の 1 位と 2 位の差が大きい局面の連なり (一本道) を一覧にする (#1579)。
- `master exit-report` に、受付の積み荷の出力 (`--enqueue-out`)、一本道の決着の判定 (`--settle-cp`・
  `--settle-max-plies`)、出口から先の元データの続きの追跡、出口の手順の照合と積み荷の処置を足した
  (#1554, #1585, #1635, #1638)。
- `master game-gaps` に、対局の線を両側で舗装する `--line` と、局ごとの優先度の `--game-priority` を足した
  (#1577, #1588)。
- `tree lines` を足し、延長の線と実戦の手の止まった理由を出す (#1589)。受付の行の `opts.settle_rounds`
  (0〜50、既定 0) で、通常の展開の後に、根の最善手・根の比較候補・木にある実戦の各手から伝播後の最善手順を
  辿り、決着していない線を伸ばし直す (#1590)。
- `master export` の注釈の depths を、取り込んだ台帳の記録からも拾う (#1636)。

### 教師データ / 評価・計測ツール

- `gensfen` に、探索中の静かな局面を確率 `--tree-sample-p` で `--tree-sample-out` に書き出す機能を足した
  (cargo feature `search-tree-sample`、native モードで先後とも探索スレッド数 1) (#1576)。
- `tournament` に、先後を固定して 1 局だけ指す `--single-game` と、開始局面までの手順を探索と千日手の裁定に渡す
  `--preserve-start-history` を足した (#1578)。
- `compare_nodes` に `--strict` を足した (#1511)。

### rshogi-core (未公開)

0.9.1 の公開後に入った、次に core を公開するときに載せる変更。公開された型の field の型が変わるので、
次の core は patch でなく minor (0.10.0) にする。追加の API は主なものだけを挙げる。

- 互換を壊す変更: `MAX_LAYER_STACK_BUCKETS` を 16 から 64 にし、`AccumulatorLayerStacks::psqt_accumulation` の型を
  `[[i32; MAX_LAYER_STACK_PSQT_BUCKETS]; 2]` (32) にした (#1586, #1592)。
- bucket の分け方の `BucketSpec` / `BucketSpec3` / `LayerStackBucketSpec` と `MAX_LAYER_STACK_PSQT_BUCKETS` を
  足した (#1586, #1592)。
- 全駒 FT の係数を i16 で読む `piece_weights()` / `piece_weight()` を足した (#1591)。
- `LimitsType::set_start_time_at` を足した (#1641)。
- cargo feature `search-tree-sample` (#1576) と `threat-width-512` (#1583) を足した。

## v1.9.0 — 2026-11-17

v1.8.0 以降の、探索・評価の高速化、USI エンジンの設定、CSA クライアント / サーバー、定跡ツールの
拡充を中心としたリリース。探索は NUMA に対応し (`NumaPolicy`、既定 none)、LayerStacks (2304 / 3072 /
1536) と threat 累積の NNUE 計算を高速化した。USI エンジンの `id name` は `RAMU` になり、
`IgnoreBookPly` の既定値が `true` に変わる。`rshogi-core` は 0.9.1 になり、公開 API は追加のみ。

詳細は各 PR を参照。

### rshogi-core 0.9.1 / ライブラリ利用者の移行

公開 API の追加のみで、移行は不要。`"0.9"` の依存のまま更新できる。

- `NumaPolicy` と、`Search` の `set_numa_policy` / `prepare_numa_networks` を追加した (#1448)。
- df-pn の最短手順モードに、証明の途中で分かった詰み手順を知らせる `solve_with_lines` (`MateLine` /
  `MateLineKind`) を追加した (#1392)。
- LayerStacks の FT 列を並べ替える `permute_ft_columns` を追加した (#1438)。
- NNUE の LayerStacks 2304 / 3072 / 1536 と threat・PSQT の累積を高速化した
  (#1423, #1425, #1429, #1430, #1431, #1432, #1434, #1437)。
- 探索スレッドの best move の変化回数を二重に数えていたのを直した (#1488)。
  `UseEvalHash=false` では EvalHash の表を確保しない (#1422)。
- df-pn の最短手順モードを速くした (#1393, #1395, #1415)。

### USI エンジン

- `BookValueTieBreak` で `BookSelectValue=true` の同値手を `count` / `depth` / `random` から選べるようにした。既定の `count` は従来どおり採択回数降順、USI 昇順で選ぶ。
- `id name` を `RAMU` にした (以前は `Shogi Engine 0.1.0`)。
- 実行ファイルと同じフォルダの `engine_options.txt` を `isready` のたびに読み、書かれたオプションを適用して固定するようにした。
  固定したオプションは `setoption` では変わらない。書き方と相対パスの扱いは `crates/rshogi-usi/README.md`。
  `book_mine` / `book_extend` / `book_rescore` / `rescore_psv` / `spsa` と `gensfen` (外部エンジン) は、エンジンの隣にこのファイルがあるとエラーで止まる。
- build 時に `RSHOGI_EMBED_SPSA_PARAMS` で `.params` を渡すと、その値を探索の既定値として焼き込めるようにした
  (`docs/build.md`)。`--source-version` に `+embedded-spsa-<hash>` が付く。
  焼き込みと `.params` の `SPSA_NET_*` は、`usi` で示す範囲 (-32768〜32767) に収めて適用する。
- `IgnoreBookPly` の既定値を `true` にした。定跡の局面を手数を無視して引くので、対局の開始前に決まった手が入る大会や途中局面からの対局でも、手数がずれた局面に当たる。手数ごとに別の手を選ぶ定跡を使う場合は `setoption name IgnoreBookPly value false` を指定する。

### CSA クライアント

- 連続対局の合間に設定ファイルの更新を検出し、`[engine.options]` の追加・変更を次局へ反映するようにした。次の LOGIN 前にエンジンの準備完了を待ち、定跡読込を初手の持ち時間へ持ち越さない。変更の反映にクライアントの再起動は不要 (`docs/csa-client.md`)。

### 教師データ / 評価・計測ツール

- `rescore_psv` の ONNX モードで、`--onnx-gpu-id 0,1` のようにカンマ区切りで複数の GPU を指定できるようにした。
  GPU ごとに `--onnx-sessions` 本のセッションを作り、空いたセッションが次のバッチを取る。出力の順序は GPU 1 つのときと
  同じで、番号を 1 つだけ指定したときの動きは変わらない。機種の違う GPU を混ぜると、どのバッチをどの GPU が処理したかで
  出力の最下位 bit が変わりうる (`crates/tools/docs/rescore_psv.md`)。

## v1.8.0 — 2026-11-04

v1.7.0 以降の、詰み探索の追加と探索の更新、定跡ファイルの読み方の拡充、定跡・SPSA・教師データの
ツールの追加を中心としたリリース。USI エンジンは df-pn による `go mate` に応答し、詰将棋のルールでの
最短手順も求められるようになった。探索は correction history と pawn history をスレッド間で共有し、
`go nodes` を全スレッドの合計で打ち切る。定跡は YaneuraOu のバイナリ形式 `.ybb`、ファイルから引く
`BookOnTheFly`、番号付きの優先定跡に対応した。`rshogi-core` は公開 API の互換性のない変更を含むため
0.9.0 になる。

詳細は各 PR を参照。

### 互換性のない変更と移行手順

- **`go mate N` は df-pn の詰み探索になる** (#1213): 従来は「N 手以内の詰みを見つけたら通常探索を
  止める」扱いだった。USI 仕様に合わせ、`N` をミリ秒の制限時間として詰みを探し、`bestmove` では
  なく `checkmate <手順>` / `checkmate nomate` / `checkmate timeout` で応答する。`go mate` の後に `bestmove` を
  待つスクリプトや GUI の連携は、`checkmate` の行を読むように直すこと。手数で上限を付ける指定は無くなった。
- **`go nodes` は全スレッドの合計ノード数で打ち切る** (#1260): `Threads` が 2 以上のとき、各スレッドが
  自分のノード数で判定していた方式から、補助スレッドを含む合計での判定に変えた。同じ `go nodes` の値でも
  探索量は従来より少なくなる。`Threads=1` の結果は変わらない。`Threads` が 2 以上で `go nodes` を使う SPRT・SPSA・
  教師生成の結果は、従来の版の結果と同じ条件として混ぜないこと。従来に近い探索量にするには、値を `Threads` 倍にする (目安)。
- **時間・ノードの制限で止まった反復の結果を返す場合がある** (#1371): 中断した反復で根の先頭に
  完了した反復と別の手が残っていれば、その手・評価値・PV を返す。根の評価値に bound を持たせ、
  USI の `info` に `lowerbound` / `upperbound` を付ける。教師ラベルを作るツール (`rescore_psv` など) は
  従来どおり完了した反復の結果を使う。`info` の評価値を記録・集計するスクリプトは、`lowerbound` / `upperbound` が
  付いた値を正確な値として扱わないこと。
- **`position` コマンドを全体で検証してから局面を更新する** (#1238): 不正な SFEN・指し手を含む
  `position` は局面を部分的に書き換えず、直前の正常な局面を保つ。同じ色の玉が 2 枚ある局面と、
  歩を打って詰ます手を拒否する。手数は 1..=`MAX_GAME_PLY` (`i32::MAX / 2`) の範囲だけを受け付ける (#1381)。
- **`MinimumThinkingTime` の宣言の下限を 0 にした** (#1312): GUI から 0 を設定できる。
  `RoundUpToFullSecond` が既定の `true` なら、エンジン側で 1000 ms に上げるので挙動は変わらない。
- **`book_backprop` の循環の解き方を後退解析にした** (#1268): `--max-iters` を削除した。`min` では
  一部の手の値と最善手が変わる。千日手の値は `--draw-value-black` / `--draw-value-white` で先後別に
  指定でき、`--draw-value` は両方に同じ値を入れる。双方が王手をかけ続ける循環はエラーにする。`--max-iters` を
  指定しているスクリプトからは外し、更新前後の出力を同じ条件として混ぜないこと。
- **CSA の対局ログ (JSONL) に `interrupted` / `censored` の結果を足した** (#1277): 中断・打切りを
  引き分けとして保存していた。勝敗集計・教師抽出では除き、KIF・replay では未決として表示する。
  外部で JSONL を読むツールは新しい値への対応が必要。
- **教師・評価ラベルを書くツールは、入力やモデルと同じ実体への出力を拒否する** (#1229, #1269)。
  対象は `yardstick_label`、`label_bench_positions`、`label_bench_dl`、`yardstick_score`、`rescore_psv`。
  出力には入力・モデルとは別のパスを指定すること。
- **`spsa` の params ファイルに形式の宣言が要る** (#1224): `# spsa-format: c-end-r-end-v1` の宣言が無い
  ファイルはエラーにする。宣言の無い既存のファイルは、末尾の 2 列が c_end / r_end であることを確かめてから
  `--assume-c-end-r-end` を付けて読む (再開時は `--resume` と併用)。旧来の step / delta の形式は読み替えない。
- **`csa_client` の棋譜のファイル名に対局の識別子が入る** (#1326): 対局開始時刻・プロセス ID・対局 ID から
  作る識別子を、末尾の対局者の組より前に挿入する。任意のテンプレートでも対局者の組を末尾に補う。
  既存の完成済みファイルは上書きせず、保存エラーにする。棋譜のファイル名を決め打ちして探しているスクリプトは、
  識別子が入った名前に合わせて直すこと。
- **`csa_client` の keepalive の既定を 60 秒から 30 秒にした** (#1326): 60 秒を前提にしたサーバー側の設定は
  見直すこと。
- **`analyze_selfplay` は CSA の対局ログを単局として集計する** (#1272): 対局ペアとして数えていた。
  CSA のログでは `--allow-partial` を付けても `--sprt` を拒否する。
- **定跡のグラフを扱うツールは既定で全コアを使う** (#1310): `book_backprop` と `book_mine master audit` /
  `rejoin` / `cycles` / `borrow value` は従来 1 スレッドだった。ほかの計算と同じ機械で使うときは
  `--threads` で数を指定する (`borrow value` には無いので `RAYON_NUM_THREADS`)。出力はスレッド数によらない。
- **`book_mine tree import` (Python のスクリプトで読んだ結果の取り込み) を削除した** (#1294)。

### rshogi-core 0.9.0 / ライブラリ利用者の移行

公開 API に互換性のない変更があるため 0.9.0 にした。`"0.8"` で依存している場合は `"0.9"` に上げること。

- `LimitsType::mate` を削除した (#1213)。詰み探索は `rshogi_core::mate::dfpn` の `DfpnSolver` を使う。
- `get_layer_stack_progress_kpabs_weights()` は `&'static [f32]` ではなく
  `ProgressKpAbsWeights` を返す。係数の再設定・reset 後も取得済みの値を保持し、
  解放済みメモリへの参照を防ぐ。スライスを取る関数には `&weights` を渡す。
  探索スタックは生成時・reset 時の係数を持つので、係数を再設定しても探索スタックを reset するまで反映されない。
- `Position::set_sfen`・`StaticPosition::from_sfen`・`Position::from_board_state_json` は、
  手数が 0..=`MAX_GAME_PLY` (`i32::MAX / 2`) の外なら `SfenError::Ply` / `Err` を返す。
  従来は負の手数や `i32::MAX` 付近の手数も受け付け、そこから指し手を実行すると手数が桁あふれした。
  CSA サーバーの `initial_sfen` と USI の `position` も同じ範囲で拒否する (USI は従来どおり 1 以上)。
- 探索は時間・ノードの制限で止まった反復の結果も返すようになった (#1371)。従来どおり完了した反復の結果だけを
  使うには `limits.return_completed_iteration = true` を指定する (既定は `false`)。深さ 1 の反復も完了していなければ
  途中の結果になるので、教師・評価ラベルに使うときは深さと `bound` も確かめる。
- `Search::clear_histories` を削除した (#1341)。新しい対局の前の初期化には `Search::clear_for_new_game` を使う。
  置換表と EvalHash は従来どおり `clear_tt` / `clear_eval_hash` で別に消す。
- 探索の内部の型を公開 API として使っている場合は次の変更に合わせる。
  - pawn history と、局面キーで引く correction history をスレッド間で共有する表 (`SharedHistories`) に移した (#1311)。
    `PawnHistory`、`HistoryTables::pawn_history`、`CorrectionHistory` の pawn / minor / non-pawn の
    取得・更新メソッド、`Position::pawn_history_index` を削除した。
  - `MovePicker::next_move(pos, history)` は `next_move(pos, history, shared)` になった。`shared` は `&SharedHistories`。
    `ThreadPool::new` と `ThreadPool::set_num_threads` は `eval_hash` の直後に `Arc<SharedHistories>` を受け取る。
    同じ探索に参加するスレッドには同じ共有の表を渡す。
  - `SearchResult` / `SearchInfo` に `bound`、`TimeOptions` に `round_up_to_full_second`、
    `SearchTuneParams` に correction history の定数、`SearchContext` に `shared`、`wasm-threads` の
    `HelperResult` に `best_bound` を足した (#1309, #1311, #1312, #1371)。構造体の
    リテラルで作っているコードは新しいフィールドを指定する。
- `StaticPosition` を追加した (#1318)。SFEN / 盤面と手駒から、利きの全升集計・NNUE の駒表・駒割を作らず
  読み取り専用の局面を構築できる。指し手の実行や評価には `into_position()` で完全な局面へ変換する。
- `Position::key_after` を公開した (#1310)。合法手を指した後の `Position::key` を、局面を進めずに求める。
- `AnalysisSession` を追加した (#1203)。局面と探索設定を固定した解析セッションで、止めた探索を
  完了した反復から再開できる。詳細は [docs/analysis-session.md](docs/analysis-session.md)。
- 玉の無い側がある局面の合法手生成 `movegen::generate_legal_allowing_missing_kings` と、
  その局面での棋譜の再生を公開した (#1303)。
- `get_layer_stack_progress_kpabs_q16_weights()` を追加した。設定済みの Q16 進行度係数を bucket mode
  によらず取得する。
- リポジトリ内の `rshogi-book` クレートを直接使う場合: `Book::len` / `Book::is_empty` は `Book::position_count`
  (テキストの `.db` の丸読みでは局面数、`BookOnTheFly` では `None`、`.ybb` ではヘッダーの局面数) に置き換えた。`Book` は `Clone` でなくなった。`probe` /
  `probe_with_explore` は定跡を `&[Book]` で受け取る (#1305, #1333)。
- 不正な SFEN・LEB128・Pairwise のモデルを読み込み時に拒否し、宣言されたテンソルを確保する前に
  payload の長さを検証する (#1236, #1327)。NNUE の SIMD は整列していない入力でも正しく動く。

### 詰み探索 (`go mate`)

- **df-pn による `go mate`** (#1213): 置換表は `MateHashMB` (既定 64) で指定する。探索中に同じ局面へ
  戻る手順は攻め方の失敗とし、打ち切り (時間・ノード数・`stop`) は不詰と区別して `timeout` を返す。
  返す手順は合法・王手の連続・詰みの終端を検証してから出す。
- **探索の進め方 `MateMode`** (#1245, #1299): `Speed` (詰めろの判定のように不詰が多い用途向け) と
  `Power` (既定。証明駒・反証駒、子の pn/dn の初期値の見積もりを使い、長手数・難問を解く) から選ぶ。
- **複数スレッドで解く `MateThreads`** (#1273, #1293): 置換表を全スレッドで共有する。最初の 1 万ノードは
  1 スレッドで解き、決まらなければ並列に切り替える。
- **最短手順 `MateShortest`** (#1321, #1339): `Tsume` は詰将棋のルール (無駄合いを数えず、同手数なら
  駒余りを避ける) での最短手順、`All` は合駒もすべて応手として数えた最短手順、`Estimate` は詰将棋の
  正解手順を最短と証明せずに速く推定する。既定の `Off` は詰むかどうかだけを速く調べる。
- 攻め方の玉が無い局面 (多くの詰将棋) を解ける (#1300)。
- 長編の詰将棋で、手順を辿るときに調べる応手を減らし、重い受け方の局面は応手ごとに推定してから証明する。
  経路に依存する不詰を覚えて使い回す (#1354, #1355, #1359, #1361, #1368, #1375, #1380 など)。
- `mate_bench` で局面集の解く時間・ノード数・手数を測れる (#1223)。`--check-leftover` で変長駒余りの
  候補を検出する (#1369)。wasm で測るベンチと Node.js の WASI 起動スクリプトも追加した (#1240)。

### USI エンジン / 探索

- **correction history に (ss-6) の continuation の項と、前の手が無いときの定数を足した** (#1309)。
  定数はすべて `SearchTuneParams` で調整できる。
- **pawn history と局面キーで引く correction history をスレッド間で共有する** (#1311): `Threads=1` では
  表の大きさ・初期値・更新式が従来と同じで、探索は変わらない。
- **`RoundUpToFullSecond`** (#1312): `false` にすると、1 手の思考時間を秒の境界へ切り上げる処理と、
  最小思考時間の 1000 ms の下限を外す。短い持ち時間で時計の倍率と探索量を比例させたいとき
  (SPSA の NPS 補正など) に使う。既定の `true` は従来どおり。
- **置換表のクリアを `Threads` 本で並列に行う** (#1378): 表を確保し直さずにゼロで埋める。
  `USI_Hash` 8 GB で、`usinewgame` と `isready` (クリア 2 回) にかかる時間が 17.7〜24.5 秒から
  3.6〜3.7 秒になった。
- **L2=64 の LayerStacks** (#1205): `layerstacks-halfka_hm_merged-{1536,2304,3072}x16x64-none` の
  edition を追加した。`edition-universal` もヘッダーの寸法から 64 幅のモデルを評価できる。
- 先後別の定跡オプション `BookEvalBlackDiff` / `BookEvalWhiteDiff` / `BookDepthBlackLimit` /
  `BookDepthWhiteLimit` を追加した (#1334)。既定 `-1` は共通の `BookEvalDiff` / `BookDepthLimit`
  を使い、従来どおり。`0` 以上を送ると root 局面がその手番のときだけその値を使う。既存のオプションと既定値は変わらない。
  depth 下限で定跡を使わなかったときの info string に、使った下限の値を添えた。`rshogi-book` の `BookOptions` に
  `eval_black_diff` 等の 4 項目 (`Option<i32>`) を足した。詳細は `crates/rshogi-book/README.md`。
- 定跡を丸読みせず、probe のたびにファイル上の二分探索で引く `BookOnTheFly` を追加した (#1305)
  (既定 `false` で従来どおり丸読み)。`sfen` 行が SFEN の文字列順に並んだ `.db` が必要で、
  `isready` のたびにファイルを開き直す。詳細は `crates/rshogi-book/README.md`。
- YaneuraOu のバイナリ定跡 `.ybb` を読めるようにした (#1331。丸読みと `BookOnTheFly` の両方)。ファイル先頭の
  magic で見分ける。`BookFile` に `.db` を指定してそのファイルが無く、同名の `.ybb` があればそちらを読む。
  `.ybb` は ponder と採択回数を持たないので、ponder は子局面を引いて補い、
  `ConsiderBookMoveCount` は等確率、`NarrowBook` は何もしない。
- 優先定跡に対応した (#1333)。`BookFile=user_book1.db` のとき、同じディレクトリの
  `user_book1-000.db`、`user_book1-001.ybb`、… を番号順に先に引き、局面が載っていなければ次へ、
  最後に `user_book1.db` を引く (各番号は `.db` / `.ybb` のどちらでもよい)。優先定跡のファイルが
  無ければ従来どおり。`rshogi-book` に、引く順のパスを返す `priority_book_paths` を足した。
- `BookOnTheFly=true` のテキスト `.db` で、手の行が無い `sfen` 行に当たったら反転局面を引き直さず
  定跡なしとする (従来は `FlippedBook` で反転局面を引いていた)。丸読みは変わらない。

### CSA クライアント / サーバー

- **棋譜の公開と取り込み** (#1196, #1197, #1198): `kifu_publish` で floodgate (wdoor) や自己対局の棋譜を
  棋譜サーバーへ送れる。`csa_client` の棋譜は wdoor と同じ書式にし、終局理由の取りこぼしを直した。
  JSONL の `meta` / `move` / `result` のプレイヤー識別子をそろえた (#1254)。
  Workers に wdoor の対局 ID・CSA 本文の取り込み API と、大会などのイベントのメタデータを足した。
- **Workers の private 招待で対局を開始・再接続できる** (#1287)。
- **Workers の棋譜を別の R2 bucket へバックアップし、欠けた棋譜を復元する経路** (#1235): `KIFU_BACKUP_BUCKET`
  が無い環境では無効。
- `csa_client` はロビーで 60 秒待つと打ち切っていたのを直し、送信ログの LOGIN のパスワードと再接続トークンを
  伏せる (#1326)。不正な CSA の指し手は panic せずエラーにする (#1225)。
- TCP の再接続を待つ間も相手の着手と時計を処理し、再接続時の残り時間を探索の上限へ反映する (#1267, #1275)。
- Lobby の未認証接続の寿命と保持数を制限し、TCP の受信行とチャットの配信に上限を設けた (#1219, #1233, #1264)。

### 対局評価と SPSA (tournament / spsa / analyze_selfplay)

- **`spsa --dispatch async`** (#1301, #1307): 1 台の中で、pair ごとに結果が届いた順に θ を更新する。
  Fischer の時計の NPS 補正 (`--nps-scaling`)、1 局の時間の上限、時間切れの率による停止を備える。
- `spsa` は確定した局の棋譜を `games.jsonl` に追記する (#1302)。
- `tournament` に `--nps-scaling` と `--cpu-affinity numa` を足した (#1325)。SPSA と同じ時計の条件で
  SPRT にかけられる。
- 両側の評価値の一致による裁定 `--adjudicate-agreement` を `tournament` と `spsa` に足し、その閾値を記録済みの
  対局から決める `analyze_selfplay --adjudication-sweep` を足した (#1307)。
- `tournament` のフィッシャー時計で、加算分まで使った消費時間が残り時間に反映されなかった問題を直した (#1199)。

### 定跡ツール

- **`book_mine tree`** (#1209, #1210, #1237, #1243, #1244, #1372, #1373, #1385, #1386): 段で待たずに
  定跡の木を読み、複数の木で 1 組のエンジンを共有する。対象のキュー、両方の手番の木から元データへの登録、
  別の機械で読んだ結果の取り込み、伸ばし直しの待ちを埋める先読みを備える。
- **`book_mine master`** (#1304, #1308, #1332, #1338, #1340, #1353, #1356, #1363〜#1367): 定跡の元データ
  (`moves.tsv`) の検査・追加・書き出し (`.db`・プリセット)・差分と、main の逆伝播による点検、
  相手の手で戻る局面と千日手の循環の点検、反駁の点検、相手の見立てごとに読み始める局面を出す `walk` を備える。
- **`book_mine borrow`** (#1306, #1383): 大きい定跡の木を借り、自分の読みで値を付けて元データに登録する。
- `book_prepwalk` を追加した (#1241)。相手の定跡の木を自分の定跡で辿り、相手の準備がどこまで続くかを調べる。
- `book_from_csa --book-of` を追加した (#1384)。指定した手番の定跡が続く間は両者の手を集計する。
- `book_mine master audit` の反駁の点検 (#1332): `--refutation-table` で、伝播後の 1 位が先を伸ばしていない手で、
  伸ばした手の最善を `--refutation-margin` (既定 1) 以上上回る局面を書き、`--enqueue-out` でその手の後の局面を根にした
  `tree enqueue --from` の行を書く。オプションを付けなければ既存の出力は変わらない。
- `book_mine borrow cut` の `--book` に `.ybb` を渡せる (#1331)。
- `book_backprop` のピークメモリを、225 万局面の `--merge replace` で 4.4 GiB から 0.93 GiB に減らし、書き出す値が循環で破られないかを
  検査する (#1257, #1295, #1298)。`book_mine` の各処理はグラフを詰めた配列で持ち、読み取り専用の局面で
  局面を引く (#1310, #1313, #1315〜#1319)。

### 教師データ / 評価・計測ツール

- `rescore_psv` の ONNX モードで、複数の入力ファイルを 1 回の実行に渡したとき、セッション (TensorRT ではモデルの解析と
  エンジンの読み込み) と入力バッファを最初に処理するファイルで作り、残りのファイルで使い回す (#1362)。小さいファイルを多数処理する
  ときの時間が縮む。CPU 推論と、DL水匠・ONNX Runtime 1.24.2・TensorRT 10.16 FP16・RTX 3080 Ti の CUDA / TensorRT 推論で、
  旧版とも 1 ファイルずつ渡す場合とも出力が変わらないことを確認した (TensorRT は同じエンジンキャッシュでの比較)。
  実行中にモデルファイルが置き換わるとエラーで止める (処理中だったファイルは Ctrl-C で打ち切った場合も含めて
  出力を空にし、次の実行で作り直す。TensorRT のエンジンキャッシュはモデルの重みを見ないので、再実行の前に
  キャッシュも消す)。`--ort-profile` は実行全体で JSON を 1 つ書く。
- `rescore_psv` の TensorRT 推論で、最後の端数バッチもゼロの特徴量で埋めて `--onnx-batch-size` 行で推論する。
  それまでに無い小さい形のバッチでエンジンを作り直さない (作り直しは 1 回数十秒かかり、作り直したエンジンでは最下位
  bit が変わりうる)。同じエンジンでは、端数をそのままの形で推論していた版と端数バッチの出力も一致した (#1362)。
- `rescore_psv` の探索は局面を動的に配り、探索スタックを `go` ごとに初期化する (#1341)。
- tools を単一の NNUE 構成だけで build できるようにした (#1342)。`edition-universal` を外した構成別の
  build で `rescore_psv` などを動かせる。手順は `crates/tools/README.md`。
- tools の native 評価経路で `progresskpabsq16` (YaneuraOu / BulletOu SFNN の整数進行度) を選べるようにする (#1345)。
  これまで明示エラーにしていた `rescore_psv` / `preprocess_psv` / `gensfen` / `rescore_hcpe` / `yardstick_label` /
  `label_bench_positions` / `bench_nnue_eval` / `verify_nnue_accumulator` / `nyugyoku_metrics` などが、USI の
  `LS_PROGRESS_COEFF` と同じ f64 の progress.bin から Q16 係数を作って使う。`eval_sfens` と `nnue_saturation` は
  `--bucket-mode progresskpabsq16` を、`ek_testset eval` は `--bucket-mode` を追加する。
- `ek_testset eval` を LayerStacks 以外の NNUE (HalfKP 系など) にも対応させる。`--progress-buckets` は省略可能になり、
  `--bucket-mode` を省いて進行度の option だけを指定した従来の呼び出しは `progresskpabs` として動く。
  出力 JSON に `bucket_mode` を追加し、LayerStacks 以外では `bucket_mode` / `progress_buckets` が `null` になる。
- `bench_nnue_eval` の進行度 bucket のマイクロベンチは、指定した方式 (f32 / Q16) で計測し、JSON に `mode` を出す。
- `psv_profile` を追加した (#1335)。PSV 教師データの手数の帯ごとの入玉 (先手玉・後手玉・相入玉)・宣言できる局面・勝敗と、シャッフル前の
  棋譜順の PSV では対局ごとの終局 (宣言勝ちか、開始・終局の手数) を集計し、`--json` で保存する。
- `policy_rollout_psv` を追加した (#1314)。dlshogi 系の ONNX モデルの policy で種の局面から指し進め、
  途中の局面を PSV に書き出す。
- `psv_entered` を追加した (#1357)。入玉の行 (どちらかの玉が敵陣三段) を抜き出し、付け直した行と元の PSV から
  dual-label PSV を 1 回の読みで作る。
- `pack_to_psv` を上限のあるメモリで流して処理し、出力を安全に置き換える (#1234)。`prep_hcpe` の shuffle は
  メモリの予算で方式を切り替える (#1330)。`preprocess_psv` などの入力の保護と再開の判定を直した (#1280, #1329)。

### ビルド

- `cargo xtask build --target` で `wasm32-wasip1` / `wasm32-unknown-unknown` を指定し、edition ごとの
  wasm を `engines/` に置ける (#1282)。USI の crate に `wasm-threads` を足した。

### 依存ライブラリ

- tokio を 1.53.3 (RUSTSEC-2026-0386)、rustls を 0.23.46 に更新した (#1204, #1261)。

## v1.7.0 — 2026-10-11

v1.6.0 以降の、対局・定跡ツールの機能追加と、USI エンジン・CSA クライアントの不具合修正を
中心としたリリース。`tournament` は先後で異なる持ち時間と勝ち裁定に対応し、定跡を展開する
`book_mine` を追加した。`book_backprop` は循環 (千日手) の扱いを直したため、既定の出力が変わる。
USI エンジンは探索中の `isready` に応答するようになり、CSA クライアントは CSA 1.2.1 の
対局不成立 (`REJECT`) と先後別の時間単位に対応した。`rshogi-core` は 0.8.1 になり、公開 API の
変更はない。探索・評価の計算は変えていない。

詳細は各 PR を参照。

### 互換性のない変更と移行手順

- **`book_backprop` の既定の出力が変わる** (#1179): 循環内の手の値を引き分けの値で
  下支えする処理を取り除いた (劣勢側が循環に入るだけで引き分けを得る扱いになっていた)。
  あわせて、連続王手の千日手を王手をかけ続ける側の負けとして扱い、同値の手は葉までの手数で
  優先を決める。全局面がラベル済みの 2,858 局面の定跡では、`min` (既定) で手の値の 2.5% と
  best の 13 局面、`replace` で 6.1% と 59 局面が変わった。更新前後の出力を同じ条件として
  混ぜないこと。収束しない場合は出力せずエラーにする。
- **CSA の受信に長さの上限を設定** (#1181): TCP / WebSocket とも 1 行 64 KiB を超える入力は
  エラーになり、接続を切断する。WebSocket の frame / message の上限は 1 MiB に下げた
  (従来は 16 MiB / 64 MiB)。
- **内蔵 CSA サーバーの着手通知の消費時間は `Time_Unit` の単位** (#1188): ミリ秒時計で
  1250 ms の着手は `T1250`、分時計で 125 秒の着手は `T2` と通知する。秒単位と決め打ちして
  解析しているクライアントは `Time_Unit` に従って換算すること。保存する CSA V2 棋譜は
  従来どおり秒単位。
- **教師データツールは入力と同じ実体への出力を拒否** (#1184): `psv_to_hcpe3`、`psv_to_jsonl`、
  `migrate_psv_move16`、`pack_to_psv`、`filter_teacher_data`、`fix_scores` は、出力に入力と
  同じパス・入力への hardlink・symlink を指定するとエラーにする。出力には通常のファイルパスを
  指定すること。`fix_scores` のインプレース更新は従来どおり使える。
- **HTTPS の root 証明書は OS の証明書ストアを使う** (#1181): reqwest 0.13 への更新による。
  最小構成のコンテナでは `ca-certificates` を入れること。
- **Rust toolchain を 1.99 に更新** (#1181): `rust-toolchain.toml` で固定している。

### rshogi-core 0.8.1 / ライブラリ利用者の移行

公開 API の変更はなく、移行は不要。

- **`Search` の破棄時に補助探索を止める** (#1183): 探索情報の callback が panic して unwind 中に
  `Search` が破棄されると、補助探索スレッドが止まらず終了待ちが続いていた。スレッドの
  終了を待つ前に停止を要求する。
- **`rust-version = "1.92"` を宣言** (#1181): Rust 1.92.0 でビルドできることを確認している。

### USI エンジン / 探索

- **探索中の `isready` に応答** (#1183): `go infinite` / `go ponder` の探索中に `isready` を
  受けると、探索スレッドの終了を待ってしまい、後続の `stop` / `quit` も処理できなかった。
  探索を止めずに `readyok` を返す。`bestmove` の後の `isready` は従来どおり置換表と EvalHash の
  準備を行う。

### CSA クライアント / サーバー

- **CSA 1.2.1 の対局不成立に対応** (#1188): `REJECT` を接続エラーとして扱い、投了・ログアウト
  していた。同じ接続で次の `Game_Summary` を待ち、成立した対局だけエンジンを初期化する。
  `AGREE` 後の 60 秒の待ち時間の制限を外し、待機中も keep-alive と停止要求の確認を続ける。
  `Game_ID` が省略された対局は、`START` で通知された ID を棋譜と再接続用の情報に保存する。
- **消費時間を先後別の `Time_Unit` で換算** (#1188): 先後で時間の単位や持ち時間が異なる対局で、
  開始手順・自分の着手・相手の着手の消費時間を正しく時計に反映する。時計と JSONL は
  ミリ秒の精度を保つ。
- **対局終了時にソケットを閉じる** (#1185): サーバーが `LOGOUT` の後に切断しないと、接続と
  受信スレッドが残り続けていた。TCP / WebSocket とも、接続の破棄時に下層のソケットを閉じる。
- **受信処理の堅牢化** (#1181): TCP の受信で、タイムアウトをまたいだ行の途中までの入力を
  捨てずに保持する。WebSocket は、不正な行を含むメッセージから一部だけを配送しない。

### 対局評価とログ集計 (tournament / analyze_selfplay)

- **後手専用のフィッシャー時計 `--wtime` / `--winc`** (#1192): 先後で持ち時間が違う対局を
  指定できる (例: `--btime 180000 --binc 2000 --wtime 600000 --winc 2000`)。省略時は
  `--btime` / `--binc` と同じ値で、既存の呼び出しの挙動は変わらない。時計はエンジンではなく
  先後に割り当てる。`meta.json` と JSONL の `settings` には解決後の `wtime` / `winc` を記録する。
  `jsonl_to_kif` は旧ログの後手の時計を先手の値で補い、加算時間も記載する。
- **先手の時計が 0 でも `go` に時計を送る** (#1192): 自己対局の共通ドライバが `go` に時計の引数を
  付けるかどうかを先手の値だけで決めていた。後手の値も見る (`gensfen` / `spsa` にも適用)。
- **勝ち裁定と開始局面の循環割り当て** (#1187): `tournament` に評価値による勝ち裁定
  `--adjudicate-win` と、開始局面を順に割り当てる `--startpos-order sequential` を追加した。
  `analyze_selfplay --by-startpos` は複数 run の開始局面別の先後成績・平均所要時間・手順数を
  合算する。同じエンジン同士で定跡の候補手を比べる用途を想定している。

### 定跡ツール

- **定跡展開ループ `book_mine`** (#1179): 末端局面の列挙 (`frontier`)、MultiPV 探索による展開
  (`expand`)、逆伝播までの周回 (`run`) を行う。`book_backprop` の処理本体をライブラリにして
  共有する。
- **`book_backprop` の追加オプション** (#1179): 別の手順で同じ局面に合流する手を候補に加える
  `--add-transposition-moves` と、探索されていない局面を値 0 の局面として扱わない
  `--skip-unsearched-children` を追加した。未探索の局面の行は出力でも変えない。

### テスト / CI

- 冗長なテスト 57 件を削除し、CI のテスト実行を cargo-nextest に切り替えた (#1189, #1191)。

### 依存ライブラリ

- Rust の依存と、Workers / Pulumi の Node 側の依存を更新した (#1181)。ONNX Runtime API 24 との
  互換性を保つため、`ort` は rc.12 に固定している。

## v1.6.0 — 2026-10-03

v1.5.0 以降の、探索と NNUE 評価の高速化を中心としたリリース。探索結果を変えない変更を
積み重ね、AVX-512 機の LayerStacks で 1 スレッドの NPS を約 2 割、HalfKP / HalfKA 系の
多スレッドの NPS を最大 1.7 倍に改善した。探索内での入玉宣言勝ちの判定を加えたため、既定
ビルドの探索結果は変わる。あわせて、探索でパス権を評価する処理と AVX2 経路の選び方を
ビルド設定に合わせて整理し、YaneuraOu / BulletOu 形式の進行度で学習した LayerStacks
モデル、複数プロセスでの NNUE の重みの共有、局面を指定した定跡手の乱択に対応した。
`rshogi-core` は 0.8.0 になり、ライブラリ利用者向けの変更がある。

詳細は各 PR を参照。

### 互換性のない変更と移行手順

- **探索のパス権評価は `search-pass-rules` を指定したビルドだけで有効** (#1118):
  パス権を扱う探索処理 (静的評価への残りパス権の価値の加算と、null move の代わりに PASS を
  使う枝刈り) を、既定で有効な否定形 feature `search-no-pass-rules` で外す方式から、肯定形の
  `search-pass-rules` を指定したときだけ入れる方式に変更した。
  - 既定ビルドと crates.io の既定構成の探索は変わらない。
  - `cargo xtask build` の preset edition と、`default-features = false` で
    `search-no-pass-rules` を指定していなかった構成は、探索のパス権評価が有効から無効に変わる。
    パス権を評価する探索が必要な場合は `search-pass-rules` を指定すること
    (xtask では `--features search-pass-rules`)。
  - 局面側のパス機能 (パス権の設定、PASS の合法性判定と生成、PASS を含む棋譜の再生) と、
    探索の root で PASS を候補手に含める処理は feature に関係なく残る。
  - `search-no-pass-rules` は何もしない互換用 feature として残しており、既存の指定はそのまま
    ビルドできる。
  - 探索がパス権を評価しないビルドで USI の `PassRights` を有効にすると、その旨を
    `info string` で表示する。
- **AVX2 経路はコンパイル時の target feature で自動選択** (#1134): `x86_64` で
  `target_feature = "avx2"` が有効なら、`simd_avx2` feature を指定しなくても Bitboard の
  AVX2 経路を使う。AVX2 対応 CPU 向けには `-C target-cpu=native` または
  `-C target-feature=+avx2` を指定してビルドすること。AVX2 経路を無効にするには feature を
  外すのではなく `-C target-feature=-avx2` を指定する。`simd_avx2` は何もしない互換用
  feature として残しており、既存の指定はそのままビルドできる。
- **tournament / spsa の `--max-moves` は開始局面までの手数を含む総手数で判定** (#1130):
  これまでは対局内で指した手数だけを数えていたため、手数付きの開始局面集では本番の手数制限より
  長く対局していた (例: 32 手目からの局面集と `--max-moves 512` で総 543 手まで)。開始局面の
  SFEN の手数欄と `moves` の手順を含めて数えるので、平手から始まる本番対局 (floodgate など) と
  同じ値を指定すればよい。「512 − 開始局面までの手数」のように補正した値を渡していた運用は、
  補正を外すこと。開始局面が既に `--max-moves` 以上の手数なら起動時にエラーになる。
  JSONL の `ply` と `--adjudicate-draw` の `movenumber` は従来どおり対局内の手数。
- **EvalHash も既定で Large Pages を使う** (#1134): USI エンジンは、置換表に加えて EvalHash も
  Large Pages での確保を試みる (新しい USI オプション `EvalHashLargePages`、既定 true)。
  既定サイズでの Large Pages の使用量は 256 MiB から 512 MiB に増え、置換表を確保し直す間は
  最大 768 MiB になる。確保できない場合は通常のページを使う。`EvalHashLargePages=false` で
  従来どおり通常のページに戻せる。ライブラリとツールは従来どおり通常のページが既定。
- **評価できない NNUE は読み込み時にエラー** (#1126): HalfKP / HalfKA 系のモデルを評価する
  処理を含まないビルドでも読み込みが成功し、評価の時点で異常終了していた。読み込み時に
  必要な feature / edition を示すエラーを返すようにした。
- **`search_only_ab` はエンジンを実行ファイルのパスで指定** (#1113): 計測前に実行ファイルの
  SHA-256 を計算するため、`--baseline` / `--candidate` に PATH から解決されるコマンド名や
  Windows の拡張子なしの名前を渡すとエラーになる。開けるファイルのパスを指定すること。
- **Linux で `Large Pages are used.` を表示しない** (#1110): Linux / Android では、置換表への
  huge page の要求 (`madvise`) の成否にかかわらず Large Pages 確保として表示していた。
  要求が通った場合は `Huge-page hint requested; actual page backing is managed by the OS.` と
  表示する。実際に huge page が使われるかは OS が決めるため。Windows の表示は変わらない。
  この文字列を解析しているスクリプトは更新すること。
- **探索結果が変わる変更**: 探索内での入玉宣言勝ちの判定 (#1132) により、既定ビルドの探索の
  ノード数・指し手が変わる。評価実験では更新前後の結果を同じ条件として混ぜないこと。
  この節以外の高速化の変更では、探索結果 (ノード数・評価値・指し手・読み筋) は変わらない。

### rshogi-core 0.8.0 / ライブラリ利用者の移行

- **`NNUENetwork` の各 variant は `Arc` を保持** (#1140): 探索開始時に重み・accumulator・
  Finny cache を型付きの評価器にまとめ、評価ごとの network の取得をなくした。
  - `NNUENetwork::HalfKP(net)` などを直接構築するコードは `NNUENetwork::HalfKP(Arc::new(net))`
    に、Dynamic variant の `Box::new(net)` は `Arc::new(net)` に変更すること。
  - 重みを共有中の `apply_net_deltas` は新しい `NetDeltaError::SharedNetwork` を返す。変更は
    共有前の net に適用するか、`init_nnue_with_deltas` / `init_nnue_from_bytes_with_deltas` で
    読み込み直すこと。`NetDeltaError` を網羅的に match しているコードは新しい variant を扱うこと。
  - `SearchState` の `nnue_stack` / `acc_cache` / `halfkx_cache` / `network_ptr` は非公開の評価器に
    統合した。直接操作していたコードは `SearchWorker::prepare_search` を使い、単独の評価には
    `NNUEEvaluator` または `evaluate_dispatch` / `ensure_accumulator_computed` を使うこと。
- **`LayerStackBucket::l1` を非公開化** (#1147): L1 を融合カーネル用に並べ替えた重みと同期させるため。
  読み取りは `bucket.l1()`、書き換えは `bucket.edit_l1(|l1| ...)`、構築は
  `LayerStackBucket::from_layers(l1, l2, output)` を使うこと。
- **`position::StateInfo::hand_snapshot` の型を `[Hand; 2]` から `Hand` に変更** (#1134):
  その局面の手番側の持ち駒だけを保存する。`state.hand_snapshot[side.index()]` で手番側を
  参照していたコードは添字を外すこと。現在局面の任意の色の持ち駒は `Position::hand(color)` で
  取得できる。過去局面の両者の持ち駒が必要な場合は各局面で別途保存すること。
- **Q16 係数は stack の生成・reset 時に取得** (#1146):
  `set_layer_stack_progress_kpabs_q16_weights` / `reset_layer_stack_progress_kpabs_q16_weights`
  を呼んでも、既存の stack は reset まで取得済みの係数を使う。係数の差し替えや
  `progresskpabsq16` への切り替えは探索前に済ませ、その後に `NNUEEvaluator::reset(&pos)` か、
  直接管理している stack の `reset()` / 再生成を行うこと (通常の探索では
  `SearchWorker::prepare_search` が行う)。`layerstack-arch` 有効時の `StackEntryLayerStacks` に
  公開フィールド `progress_q16: [i64; 2]` と `progress_q16_valid: u8` を追加した。構造体リテラルで
  初期化していたコードは `[0; 2]` と `0` を指定するか、`new()` / `Default` を使うこと。
- **`search::SearchContext` に `entering_king_rule` を追加** (#1132): 探索内の入玉宣言勝ちの判定に
  使う。構造体リテラルで構築しているコードはこのフィールドを指定すること。
- **`search::OrderedMovesBuffer` と `search::ORDERED_MOVES_CAPACITY` を削除** (#1122):
  qsearch が指し手を先にまとめて取り出すためのバッファで、qsearch 自身が唯一の利用者だった。
  代わりの型はない。`search-stats` の計数名 `qs_moves_generated` は `qs_moves_picked` に変わった。
- **`TranspositionTable::uses_large_pages()` は Windows の Large Pages 確保だけを表す** (#1110):
  Linux / Android では false を返す。huge page を要求したかどうかは新しい
  `huge_page_hint_requested()` で確認できる (`Search` の `tt_uses_large_pages()` /
  `tt_huge_page_hint_requested()` も同じ)。
- **LayerStacks 非対応ビルドで LayerStacks モデルを読んだときのエラー種別** (#1126):
  `InvalidData` から `Unsupported` に変わった。
- **既定 feature から `search-no-pass-rules` を削除** (#1118): 上記の移行手順を参照。
- **移行不要の追加**:
  - 静的な LayerStacks モデルを直接読む `NNUENetwork::load_static_layer_stacks` (#1124)。
  - `nnue::LsFeatureSpec` に既定実装付きの `feature_indexer(perspective, king_sq)` を追加し、
    `nnue::pack_bonapiece` を `const fn` にした (#1148)。
  - 既定では無効の feature: `search-pass-rules` (#1118)、`prepacked-nnue` (#1108)、
    `allocation-stats` (#1097)、`tt-write-stats` (#1105)。

### 探索・NNUE 評価の高速化

数値は Zen 5 (Ryzen 9 9950X3D2、AVX-512 VNNI 対応)・Windows での各 PR の実測。

- **LayerStacks** (#1134): 探索結果を変えない 10 の変更で、1 スレッドの探索区間の NPS が
  +19.6〜22.9% になった。主な効果は、AVX-512 で L1 (1536→16) の積和が 1 本の依存チェーンに
  なっていたのを複数に分けたこと (単独で +9%)。ほかに、指し手ごとの冗長な再検査の省略、
  駒の配置更新と王手情報の更新の効率化、遠方駒の利きテーブルのコンパイル時生成など。
  YaneuraOu (`USE_LAZY_EVALUATE` 有効) との movetime NPS の比は、1 スレッドで 0.74 → 0.90、
  16 スレッドで 0.76 → 0.91 になった。
- **LayerStacks の追加改善**: FT 出力の変換と L1 の積和を 1 つの VNNI カーネルに融合した (#1147)。
  ほかに、Finny refresh の固定費 (#1148)、pin と王手升の計算 (#1145)、AVX-512 での 1 手差分更新の
  コピー (#1162)、置換表と EvalHash の prefetch の位置 (#1164, #1166, #1170)、メモリの書き込みと
  読み出しの幅の不一致 (#1159, #1160, #1161)、指し手生成 (#1153)、1 手詰め判定 (#1156)、
  停止判定 (#1150) の固定費を減らした。
- **HalfKP / HalfKA 系** (#1136, #1137, #1138, #1140):
  - 探索で Finny cache を使い、玉が動いたときなどの accumulator の作り直しを軽くした (#1138)。
    1 スレッドの NPS は HalfKP 256 で +11%、HalfKA_hm 1024 で +39%。固定 edition
    (`edition-halfkp-crelu`、`edition-halfkx` など) が対象で、`edition-universal` には適用されない。
  - affine 層に AVX-512 経路を追加した (#1136)。HalfKA_hm 1024 で +14%。
  - 特徴量の列挙の固定費を減らした (#1137)。HalfKP で +4〜5%。
  - 評価ごとに共有の network を取得していたのをやめた (#1140)。16 スレッドの NPS は
    HalfKP 256 で 1.61 倍、HalfKA_hm 1024 で 1.69 倍。
- **Q16 進行度による評価器の選択** (#1146): `LS_BUCKET_MODE=progresskpabsq16` の係数の読み出しを
  ロックなしにし、進行度を駒の差分から増分計算する。NPS +9.5%。
- **メモリ確保と並べ替えの削減** (#1098, #1100, #1102, #1104, #1122): 読み筋の保存や root の
  候補手の並べ替えでの、毎回のメモリ確保や不要な並べ替えを減らした。qsearch は指し手を
  1 手ずつ取り出す方式にした。

### NNUE / 評価処理

- **YaneuraOu / BulletOu 形式の進行度による評価器の選択** (#1096): YaneuraOu / BulletOu の
  progress で学習した LayerStacks モデルを、学習時と同じ整数の閾値で評価器に振り分ける
  `LS_BUCKET_MODE=progresskpabsq16` を追加した。tatara で学習したモデル向けの
  `progresskpabs` はそのまま使える。教師データ作成などの native ツールはこの方式に
  対応しておらず、指定すると読み込み時にエラーになる。
- **展開済みの重みを複数プロセスで共有** (#1108, #1119): `prepack_nnue` で LayerStacks モデルを
  展開済みの形式に変換し、`prepacked-nnue` feature 付きのエンジンの `EvalFile` に指定できる。
  Windows では読み取り専用で共有するため、同じモデルを複数プロセスで読むと私有メモリが減る
  (4 プロセスで約 1.99 GB → 約 1.09 GB、Windows 11 での実測)。稼働中でもファイルの rename と
  削除による差し替えができ、次の読み込みから新しいモデルが使われる。Windows 以外では
  各プロセスが読み込む。展開済みのファイルは元の `.bin` より大きい。
- **診断ツールで LayerStacks モデルを読めない不具合を修正** (#1124): `nnue_saturation`、
  `eval_sfens`、`verify_nnue_accumulator` と、`bench_nnue_eval` の LayerStacks 専用モードが、
  ビルド時の feature の組み合わせによって LayerStacks モデルを読めずにエラーになっていた。
  `bench_nnue_eval` の LayerStacks 専用モードの arch 表示は、`LayerStacks-1536-16-32-CReLU` の
  ようにモデルの構成を含む形になった。

### USI エンジン / 探索

- **探索内で入玉宣言勝ちを判定** (#1132): これまでは root 局面でしか宣言勝ちを判定しておらず、
  数手先で宣言できる局面を勝ちとして読めなかった。入玉局面では宣言の条件をそろえられず、
  最大手数の引分になる例があった。YaneuraOu と同じく、探索中のノードでも宣言勝ちを判定する。
  `EnteringKingRule` が `NoEnteringKing` の場合は従来どおり。
- **局面を指定して定跡手を乱択する `BookExploreFile`** (#1133): ファイルに局面と定跡手を
  列挙すると、その局面だけ、列挙した手のうち合法で定跡にある手から等確率で選ぶ。評価値や
  採択回数による絞り込みは、その局面では適用しない。既定は空 (無効)。
- **千日手判定の修正** (#1121): 手番側が持ち駒を持つ局面を SFEN で与えて開始し、その局面に
  戻ったとき、通常の千日手ではなく優等局面と判定していた。このためエンジン自身の千日手の
  検出が 1 周期 (4 手) 遅れていた。平手や持ち駒のない開始局面には影響しない。
- **置換表のメモリページ表示の更新** (#1114): `USI_Hash` の変更などで置換表を確保し直し、
  Large Pages / huge page の利用状況が変わったときにも表示を更新する。通常のページに
  戻った場合は `The TT now uses regular pages.` を表示する。
- **mimalloc を使うビルド** (#1112): rshogi-usi に、メモリ確保に mimalloc を使う
  `mimalloc` feature を追加した。既定では無効。
- **`use-lazy-evaluate` をビルド時に選択可能** (#1127, #1128): 置換表にある評価値を
  PV 以外のノードで再利用する (YaneuraOu の `USE_LAZY_EVALUATE` 相当) エンジンを、
  `--features use-lazy-evaluate` でビルドできる。置換表の衝突によって探索木が変わりうるため、
  計測・実験用とする。既定では無効。再利用するノードで NNUE の差分計算をしないように
  改め、多スレッドでの速度低下を解消した。
- **1 手詰め用の表の修正** (#1106): `mate` の公開表 `NEXT_SQUARE` が、縦・横・斜めのどれにも
  並ばない 2 升にも値を返していた。現在の探索はこの表を使っていない。

### ビルド

- **xtask で追加 feature を指定** (#1120): `cargo xtask build --edition <preset> --features <名前>`
  で、`mimalloc`、`prepacked-nnue`、`search-pass-rules`、`use-lazy-evaluate`、診断用の
  feature を preset に追加してビルドできる。出力名は
  `rshogi-usi-<edition>+<feature>` の形になる。追加しない場合の出力名は従来どおり。
- **行情報付きの本番相当プロファイル** (#1103): 本番と同じ最適化設定でソースの行情報を残す
  `production-profiling` プロファイルを追加した。性能解析用で、速度比較には通常の
  `production` を使うこと。
- **依存 feature の整理** (#1125): CSA クライアント / サーバー系の crate が、使わない NNUE の
  実装を既定 feature 経由で取り込んでいた。このため、特定の edition の rshogi-usi と
  CSA クライアントを 1 回の cargo 呼び出しでビルドするとエラーになっていた。
  あわせて未使用の依存を削除した。

### 計測・診断ツール

- **`search_only_ab` のレポートに実行ファイルの SHA-256 を記録** (#1113): JSON レポートの
  `binaries` に、baseline / candidate の SHA-256 とサイズを記録する。
- **探索中のメモリ確保の計数** (#1097): `allocation-stats` feature 付きのビルドで、探索の
  段階ごとのメモリ確保回数を `info string allocation_events` として表示する。
- **置換表への書き込み結果の計数** (#1105): `tt-write-stats` feature 付きのビルドで、
  置換表への書き込みがどう扱われたかを 9 種類に分けて `info string tt_write_events` として
  表示する。
- **tournament の評価値の記録** (#1099): USI の `info` 行を項目ごとに更新すると、深さと
  評価値・読み筋が別の反復のものになることがあった。深さ・評価値・読み筋が 1 行に揃った
  主 PV を `eval.last_exact_primary` として別に記録する。

### 依存ライブラリ

- `windows-sys` を 0.61.2 に更新した (#1115)。

## v1.5.0 — 2026-09-20

v1.4.0 以降の探索・対局運用の不具合修正と、教師データ・SPSA ツールの拡張をまとめた
リリース。`ponder`（相手の手番中に先に考える機能）の時間管理、読み筋と中断結果の
整合性、CSA サーバーの終局復旧、対局ログの保存と統計判定を修正した。LayerStacks の
設定変更と `rshogi-core` 0.7.0 の API 移行が必要になるため、更新前に以下の「互換性のない変更と移行手順」とライブラリ利用者の移行説明を
確認すること。

詳細は各 PR を参照。

### USI エンジン / 探索

- **ponder の通知と時間管理** (#1043, #1049, #1050, #1080): 探索初期化前の
  `ponderhit` が失われて応答を待ち続ける不具合と、`ponder` 中に時間・ノード上限で
  `bestmove` を返してしまう不具合を修正。`movetime` / `rtime` で指定した探索時間は
  `ponderhit` の時点から計測する。ノード予算には `ponder` 中のノードも含む。
  合法手がない局面でも、`ponder` は `ponderhit` または `stop`、`infinite` は `stop` を待つ。
- **読み筋と中断結果の整合性** (#1081, #1082, #1086): 別の候補手の読み筋が混ざり、
  移動済みの駒を再び動かすなどの不正手を報告する不具合を修正。出力する読み筋（PV）は
  全合法手で検査し、不正な続きがあれば直前で打ち切る。`ponder` の手も検査済みの読み筋から選ぶ。
- **探索中断時と合法手がない局面の結果** (#1081): 探索中断時は、最後に完了した深さの
  指し手・評価値・読み筋を揃えて返す。
  王手されていなくても合法手がない局面は敗北として評価する。
- **探索結果のキャッシュ（置換表）の修正** (#1044, #1060, #1061): 複数スレッドからの
  読み書きによる未定義動作を除去。1 手詰めを異なる深さで再利用した際に詰みまでの距離が
  ずれる不具合と、枝刈りのための子探索を中断した際に仮の値を保存する不具合を修正した。
- **手番を放棄するパスを扱うルール向けのビルド** (#1048, #1063):
  パスを通常の座標として読み、異常終了したり別の手に
  変換したりする不具合を修正。`PassMoveBonus` が最初の手の選択や複数候補表示（MultiPV）に
  反映されない不具合も修正した。非ゼロのボーナスではパスの探索ノード数が増える場合がある。
- **更新前後の比較**: 内部の読み筋生成 (#1086)、詰み距離・中断処理 (#1060, #1061, #1081)、
  パスの評価 (#1063) の修正で、該当条件の探索結果が変わる。評価実験ではエンジンの版を
  記録し、更新前後を同じ条件の結果として混在させない。

### NNUE / 評価処理

- **CPU による評価値の不一致を修正** (#1053): qa255 活性化を使うモデルで、積和の途中の
  飽和により SSSE3 / AVX2 などの評価値が SSE2 と異なる不具合を修正した。
  該当モデルの過去の評価値・探索結果を比較する際は、エンジンの版と CPU 経路を確認すること。
- **NNUE と履歴参照の安全性** (#1054, #1059, #1062): NNUE 計算時に未初期化の整数値を
  作る処理と、指し手の並べ替えで破棄済みの履歴を参照できる問題を修正。
  公開 API の範囲外添字や不正な過去状態へのリンクも検査するようにした。
- **モデル読み込み** (#1033, #1058): EffectBucket 対応の固定構成で、ヘッダーの `E4=` 表記を
  読み込めない不具合を修正。可変構成でも `NNUE_ARCHITECTURE` の明示指定を反映し、
  誤記された特徴量ヘッダーを補正できるようにした。HalfKP のモデル内 `FV_SCALE` は
  1〜128 を有効範囲とし、不正値は 24 として扱う。正の USI 上書き値は引き続き優先する。
- **評価の再利用とメモリ配置** (#1035, #1037): 確保されるだけで探索に使われていなかった
  `EvalHash` を有効にし、同一局面の NNUE 再計算を省く。`UseEvalHash=false` で無効化できる。
  Linux では NNUE 重みのメモリに Huge Page（大きなメモリページ）の利用を要求するようにした。
  共有重みへの効果は OS の共有メモリ向け Huge Page 設定に依存する。

### 互換性のない変更と移行手順: LayerStacks の評価器選択を明示

LayerStacks は局面に応じてモデル内の評価器（bucket）を選び分ける。
格納数はモデルが持つ評価器の数、選択数は局面に応じて使う評価器の数を指す。

- **設定名と必須指定** (#1013): 局面に応じた評価器の選択方法（routing）の名前を
  `progress8kpabs` から `progresskpabs` へ変更。旧名はエラーになる。
  USI では `LS_BUCKET_MODE=progresskpabs`、`LS_PROGRESS_BUCKETS=<学習時の bucket 数>`、
  `LS_PROGRESS_COEFF=<progress.bin>` を指定する。KingRank9 は `LS_BUCKET_MODE=kingrank9`
  のみを指定する。
- **モデル形式と評価器の数** (#1013): NNUE の version はファイル構造の判別専用で、選択方法の推測には使わない。
  旧 F20 の格納 9 bucket モデルを `floor(p×8)` で学習した場合は `LS_PROGRESS_BUCKETS=8`
  を指定する。未指定、格納数超過、KingRank9 と格納数 9 以外の組み合わせは
  `isready` / native ツール初期化時にエラーになる。
- **評価器を 1 個だけ使う場合** (#1013): `LS_PROGRESS_BUCKETS=1` は常に bucket 0 を使う。
  この場合のみ `LS_PROGRESS_COEFF` は不要。
- **既存 run の再開** (#1013): gensfen の native LayerStacks 生成条件の記録に
  `bucket_mode` / `progress_buckets` が加わった。変更前の run は条件の照合に失敗するため
  再開できない。新規 run として作り直すこと。
  この設定変更に伴う `Progress8KPAbs` → `ProgressKPAbs` などの API 改名については、
  core 0.6.0 を利用していれば追加対応は不要。

### rshogi-core 0.7.0 / ライブラリ利用者の移行

`rshogi-core` 0.7.0 を crates.io に公開した。engine の v1.5.0 と core は別系列であり、
以下は core 0.6.0 を利用するコードの移行点である。

- **履歴調整用の公開定数を削除** (#1076): `search::history` で定義され、`search` から
  再公開されていた以下の 10 個を削除した。実探索では未使用だったため、削除自体で探索は変わらない。
  参照するコードは `search::SearchTuneParams` の対応フィールドへ移行すること。
  既定値は `SearchTuneParams::default()` で取得できる。

  `TT_MOVE_HISTORY_BONUS`, `TT_MOVE_HISTORY_MALUS`, `CONTINUATION_HISTORY_WEIGHTS`,
  `LOW_PLY_HISTORY_MULTIPLIER`, `LOW_PLY_HISTORY_OFFSET`, `CONTINUATION_HISTORY_MULTIPLIER`,
  `PAWN_HISTORY_POS_MULTIPLIER`, `PAWN_HISTORY_NEG_MULTIPLIER`,
  `CONTINUATION_HISTORY_NEAR_PLY_OFFSET`, `PRIOR_CAPTURE_COUNTERMOVE_BONUS`。

  対応フィールドは小文字の同名。ただし `CONTINUATION_HISTORY_WEIGHTS` は
  `continuation_history_weight_1`〜`continuation_history_weight_6` に分かれる。
  削除した TT 用の 2 定数は実探索の既定値と異なっていたため、旧値のコピーには注意すること。
- **`tt::ProbeResult<'a>`** (#1044): ライフタイム引数が 1 個必要になり、取得元の置換表を
  借用する。型を明記するコードは `ProbeResult<'_>`、保持する構造体などは
  `ProbeResult<'a>` として表の生存期間に結び付ける。結果を使い終える前に表を破棄・resize
  するコードはコンパイルできないため、書き込みを終えてから表を変更すること。
- **`MovePicker` の履歴引数** (#1062): `new` / `new_evasions` / `new_probcut` の
  `[&PieceToHistory; 6]` は `[ContHistKey; 6]` に変更。履歴がない位置は
  `ContHistKey::null_sentinel()` を渡す。
- **HalfKP の未初期化領域の作成** (#1054): 公開されている
  `nnue::prelude::AccumulatorHalfKP::new_uninit()` の戻り値は `MaybeUninit<Self>` に変更。
  すぐに使える値が必要なら `new()` を使うこと。未初期化領域を使う場合は、構造体全体を
  初期化してから値を取り出す必要がある。
- **局面入力の検査** (#1042, #1046, #1047, #1051): JSON 復元後に合法手を実行すると
  内部状態の未初期化で異常終了する不具合を修正し、盤上と持駒の総数超過を拒否する。
  JSON の盤面座標と strict replay は、指し手・座標の末尾に余分な文字がある入力をエラーにする。
  自前の字句検査には新しい `Move::from_usi_strict` / `Square::from_usi_strict` を使える。
  既存の `from_usi` の末尾許容動作は維持する。
- 歩・香の最終段、桂の最終 2 段への打ち・不成を入力手の検査で拒否するようにした (#1047)。
  該当する棋譜・定跡は修正すること。`book_backprop` でもこれらの不正手を逆伝播から除外する。
  一方、strict replay が合法な歩・香・角・飛の不成まで拒否していた不具合は修正した (#1046)。

### CSA サーバー

- **千日手の裁定** (#1045): 短い探索用の履歴だけを使い、長い周期の千日手を見落としたり、
  連続王手を早く終局させたりする不具合を修正。開始局面からの全履歴で同一局面の 4 回目を
  判定し、その間ずっと王手を続けた側を反則負けとする。
- **Workers 版の終局復旧** (#1078): 終局処理中の障害で、棋譜保存・結果通知が行われないまま
  対局が残る不具合を修正。裁定・終局時刻を通知前に保存し、中断後は保存済みの内容で
  再開する。棋譜出力の再試行情報を保持し、出力できない場合も指し手の原本を残す。
  観戦者への送信失敗で終局確定が止まる問題も修正した。
- **運用上の注意** (#1078): 配信の成否が不明な接続は、重複送信を避けるためコード 1011 で閉じる。
  裁定保存前に失われた入力の復元と、旧版の進行中データの移行は対象外。
  更新は進行中の対局がない状態で行うこと。

### 対局評価とログ集計 (tournament / analyze_selfplay)

- **対局履歴をエンジンへ送信** (#1039): 毎手の現在局面だけでなく、開始局面と全指し手を
  `position sfen ... moves ...` で送る。エンジンが反復・連続王手を探索で参照できるようになった。
  履歴の基点は開始局面ファイルの手順適用後で、毎局・再試行でリセットする。
  パス権は基点の値から手順再生で消費する。開始手順・応答手は全合法手で検査し、不正手による
  異常終了も防ぐ。共有対局処理を使う SPSA にも適用される。
  **旧版と探索条件が異なるため、評価実験・SPSA の結果は更新前後を混在させないこと。**
- **ルールによる自動終局** (#1036): 同一局面の 4 回目で千日手、連続王手なら王手側の
  反則負けとする。SPSA にも適用される。`--adjudicate-resign` / `--adjudicate-draw` で
  評価値による裁定も選べる（既定は無効）。千日手・引分裁定は通常の引分として集計する。
  `analyze_selfplay` は全 result 行の終局理由分布と `max_moves` 到達率を表示する。
- **開始局面の再現性** (#1022): `--seed` を追加。同じ seed・開始局面列・ペア番号なら、
  並列数や完了順によらず同じ開始局面を割り当てる。seed は `meta.json` に記録する。
- **ペアの欠落と中断時の保存を修正** (#1066, #1068): 実行中に対局目標を増やすと先後交換の
  ペアが分断される不具合と、Ctrl-C・worker 失敗後に回収した結果を捨てる不具合を修正。
  中断・失敗は `run_status` と非ゼロ終了コードで示し、正式な SPRT 採否を表示しない。
- **不完全なログの集計** (#1069): 欠落・破損を除外した残りだけで正式な SPRT 判定を出す
  不具合を修正。既定ではエラー終了し、`--allow-partial` で部分集計だけを許可する。
  この場合も判定は `invalid`。勝者省略時の先後交換と、決着局勝率の表示も修正した。
- **SPRT の計算と引数** (#1065, #1090): 件数ゼロのカテゴリがあると確率の総和が 1 を
  超える計算を修正。過去ログの LLR（採否を決める統計量）と判定が変わる場合があるため、
  再解析時は使用版を記録すること。
  `--sprt-nelo0 -10 --sprt-nelo1 0` のようなスペース区切りの負値も受け付ける。
- **出力の保護とファイル名** (#1070, #1083): ラベルの衝突で別カードが同じファイルに
  書き込む不具合と、既存結果を上書きする不具合を修正。新規 run には新しい出力先を使うこと。
  JSONL 名は `pair-0-1__baseline-vs-candidate.jsonl` のように index と表示ラベルを含む。
  旧名を固定したスクリプトは新形式か meta による選択へ更新すること。旧ログは引き続き読める。

### SPSA / NNUE 重みの調整

- **LayerStacks の重み調整** (#1027, #1028, #1029): `generate_net_spsa_params` で
  調整対象の `.params` を作り、`--spsa-net-spec` 付きエンジンで整数差分を試し、
  `apply_net_spsa_params` で結果を新しい `.bin` へ反映できる。
  対象は出力層の重み・バイアス、特徴変換層のバイアス、第 2 全結合層の重み。
  反映元モデルの SHA256 を metadata または `--expected-net-sha256` で照合する。
  エンジンの未知の起動引数は、従来の無視からエラーへ変更した。
- **エンジンの再利用と再試行** (#1040): batch ごとの再起動をやめ、run 全体でエンジンを
  再利用する。通信切断などは `--engine-retries` で再試行でき、ノード制限探索にも
  `--nodes-timeout-ms`（既定 10 分）を設ける。期限超過の結果は勝敗に採用しない。
  プロセス内の乱数状態などが変わり得るため、実エンジンの結果が旧版と同一とは限らない。
- **Linux の CPU 配置** (#1093): 既定で各 worker のエンジンを同一 NUMA node 内の CPU に
  固定する。必要な CPU 集合が確保できない場合や構成を読めない場合はエラーになる。
  従来の OS 任せの配置には `--cpu-affinity off` を指定する。非 Linux の既定は `off`。
  実験の比較時は配置条件も揃えること。
- **調整対象外の値と既定値** (#1067, #1072): `--active-only-regex` の対象外の有効項目が
  エンジンに送られず、保存した baseline と異なる設定で対局する不具合を修正。
  USI で宣言する SPSA 既定値も実探索の値に揃えた。旧 `.params` は自動変更しないため、
  旧 run を比較する際は使用ファイルとエンジンの実設定を確認すること。
- **入力・再開時の注意** (#1032, #1073, #1075): コメント付き `[[NOT USED]]` 行を
  再読込すると有効に戻る不具合を修正。旧 `state.params` / `final.params` は再開前に
  `[[NOT USED]]` を `//` コメントの手前へ移すこと。同名項目、同一係数の別表記、翻訳先の
  衝突は拒否するため、意図を確認して 1 行にまとめる。NaN・無限大や計算が非有限になる
  schedule も拒否する。早期停止指標の範囲の説明を 0〜2 に訂正した。
- **CSV 出力の保護** (#1074): `spsa_stats_to_plot_csv` が入力と同じファイルを出力先に
  指定すると入力を壊す不具合を修正。途中で不正行を検出した場合も既存出力を保持する。

### 教師データ / 評価・計測ツール

- **必要な行だけ再評価** (#1001, #1004, #1017): `psv_select_by_mask` で bitmap が示す
  PSV 行を抽出し、`psv_scatter_by_mask` で再評価した score だけを元の行へ書き戻せる。
  `preprocess_psv --moved-mask` は葉局面への置換で局面が変わった出力行を記録する。
  全行を再評価せず、変更行だけを処理できる。
- **ラベル退避とテストセット出力** (#1006, #1014): `psv_dual_label dump-scores` で通常 PSV の
  score 列を別ファイルへ退避できる。`ek_testset export-hcpe` で入玉テストセットを
  yardstick 用 hcpe に変換できる。評価値欠損は既定でエラーとし、
  `--allow-missing-eval true` を指定した場合だけ欠損行を除外する。
- **重複除去時のシャッフルとバッファ** (#1009, #1010): `psv_dedup_partition --shuffle-seed`
  で重複除去後に partition 内の順序を入れ替えられる。同じ入力・partition 数・seed で再現可能。
  `shuffle_psv` と順列の分布は同一ではない。出力バッファは省略時に合計予算 1 GiB を基準に
  自動設定するため、従来のメモリ使用量に揃えたい場合は `--partition-buffer-kb 64` を指定する。
- **rescore_psv の評価器設定検査** (#1034): `--ls-progress-buckets` とモデルの格納数が
  不一致でも無警告で評価でき、誤った評価値を出していた問題を修正。
  格納数より少ない選択数で学習した旧モデルには `--allow-routing-buckets-mismatch` を指定する。
- **NNUE score の別ファイル出力** (#1034): `rescore_psv --out-scores` を NNUE 静的評価でも
  利用できる。i16 の score ファイルを出力し、`.in-progress` / `.done` による中断再開に対応。
  エラーを含むチャンクは書き込まない。再開条件には NNUE の path・size・mtime、評価器の選択設定、
  progress 係数の SHA256、FV_SCALE 変換を含む。
- **飽和率の計測を修正** (#1055): Threat モデルの飽和率が駒配置の
  成分だけで計算されていたため、実際に評価へ入力する Threat 合成後の値を測るようにした。
  Threat 合成前だけを測った旧版の飽和率は、修正後と同条件として比較しないこと。
- **固定局面の評価時間を計測** (#1056): `bench_nnue_eval` の `full` モードで評価計算のみの
  時間を測る際に、準備済みの内部状態と異なる局面を渡す不具合を修正。
  準備した状態に対応する固定局面を測るようにした。該当する旧版の測定値は、修正後と
  同条件として比較しないこと。
- **静的評価と探索値を区別** (#1057): `compare_eval_nnue` は既定の探索比較に加えて `static` モードを追加し、静的評価と USI cp を
  区別する。詰みは通常の cp 統計から除外し、蒸留成立性の閾値判定は削除した。
- **USI 待機と設定反映** (#1057, #1071): エンジン終了や `info` の連続送信で待ち続ける
  不具合を修正。benchmark は期限超過を測定成功に含めず、`book_extend` / `book_rescore` は
  途中評価を保存しない。benchmark で無視されていた `--eval-hash-mb` / `--use-eval-hash` も
  反映するため、過去測定と比較する際は実際の設定を確認すること。
- **A/B 性能計測 (search_only_ab)** (#1041, #1089): Windows ETW 計測で末尾イベントが欠け、CPU cycles を
  過少集計する不具合を修正。欠落を検出した run は正常値として返さない。
  `--alternate-rounds` で ABBA / BAAB の順序を交互にでき、JSON の `blocks` に局面・round ごとの
  実行順と比を記録する。既定の順序は維持する。

### 依存ライブラリの安全性修正

- `lru`、`h2`、`rustls` の既知の問題に対応した依存更新を含む (#1005, #1007, #1092)。
  対象は RUSTSEC-2026-0253、RUSTSEC-2026-0258、RUSTSEC-2026-0285。

## v1.4.0 — 2026-08-13

v1.3.0 後の性能改善と教師データパイプライン拡張のリリース。NNUE 推論・探索・局面処理の
性能改善バッチ、dual-label PSV (1 レコード内に base + DL の 2 ラベルを原子的に保持する
教師形式) の生成・検証パイプライン、LayerStacks の KingRank9 bucket mode と
runtime-dimensional universal edition、CSA server の入玉宣言ルール設定駆動化と検索・観戦系
API、gensfen の resume / クラッシュ耐性、Windows 対応の一括修正が中心。

詳細は各 PR を参照。

### 性能改善 (NNUE / 探索 / 局面処理)

特記なき項目は search_only_ab による ABBA x3 の固定時間計測 (括弧は測定窓)。数値は各 PR 本文の実測。

- **LayerStacks L1 activation の AVX2 化** (#983): NPS +1.62% (10s)
- **Finny accumulator 更新の tile 化** (#984): NPS +3.54% (10s)。AVX-512 有効 build 向けの
  zmm tile path は #996 で追加
- **LayerStacks copy + diff 更新の融合** (#985): NPS +4.12% (10s)
- **LayerStacks 出力活性の融合** (#986): NPS +2.24% (10s)
- **Finny cache accumulator コピー削減** (#987): NPS +3.12% (10s)
- **StateInfo の in-place 更新** (#988): NPS +1.70% (5s)
- **千日手履歴の直接 index 化** (#989): NPS +1.22% (10s)
- **continuation correction table のキャッシュ** (#990): NPS +0.28% (10s)
- **mate1ply の gold-like piece キャッシュ再利用** (#991): NPS +1.21% (10s)
- **冗長な空 pin check の除去** (#992): NPS +0.71% (10s)
- **LayerStacks fast path の changed-index 収集 defer** (#940): NPS +2.65% (5s)
- **動的 LayerStacks (runtime-dimensional universal) の更新性能改善** (#951): 現行動的版比
  **+32.80%**、固定次元版比 -7.29% まで縮小 (WASM・1 thread・固定ノードのベンチ計測)

### NNUE モデル対応

- **LayerStacks KingRank9 bucket mode** (#936): YaneuraOu KingRank9 互換の 9-bucket 構成
- **universal edition の runtime-dimensional 化** (#950): モデルヘッダー駆動で任意次元の
  LayerStacks / HalfKX を固定 edition 列挙なしに読み込む。underscore 形式 FT ヘッダー
  (`HalfKA_hm` 等) の受理は #952
- **nnue_saturation** (#924, #925): LayerStacks 活性飽和率の実局面計測ツール

### 教師データパイプライン (dual-label PSV / gensfen)

- **dual-label PSV パイプライン**: `rescore_psv --out-scores` (i16 sidecar) と
  `psv_gate_by_king_zone --out-mask` (入玉ゲート bitmap) の出力 (#997)、CLI の base/override
  語彙統一 (#998)、生成・逆抽出・fail-closed 検証ツール `psv_dual_label` (#1000)。
  学習側 (tatara v0.7.0 の `--dual-label-psv`) と実データ 11,468,800 局面で loader batch stream
  の bit 一致を検証済み
- **shuffle_psv に段階削除フラグ** (#999): ピークディスク 3x → 2x
- **gensfen**: 数日規模の無人生成でデータを失わない resume / クラッシュ耐性 (#937、互換性変更
  は下記)、異常終局の偽勝敗ラベル排除と千日手・入玉宣言勝ちの裁定 (#935)、`--fv-scale`
  override と control.json 動的制御 (#964)、`--omit-diversions` (#966)、hcpe3 policy 分布を
  dlshogi 参照実装の既定に一致 (#973)、pack 形式の replay 整合性を hcpe3 と同等に (#974)
- **relabel_psv**: diversion の result 整合性フィルタ (drop-contaminated) (#933)
- **PSV move16 を実 YaneuraOu 形式 (A) に一本化** (#932)、hcpe → PSV 変換 `hcpe_to_psv` (#931)
- **nyugyoku_metrics**: 宣言ルール距離ペア順序一致指標 (#967)、探索読み切り詰み距離
  concordance (#972)

### 探索

- **update_all_stats の SF 追従 3 点 + LMR allNode depth スケールの tunable 化** (#927)
- **固定 depth 探索の動的 depth-liveness guard** (#938)
- **cutoff_cnt クリアの修正** (#979, #980): 探索開始時 stack[0]/[1] と毎 go の全スロット

### CSA server / client

- **入玉宣言ルールの設定駆動化** (#955, #956, #960): 24 点法 / 27 点法を env / CLI で切替、
  マッチ単位で永続化、Game_Summary で広告し client がエンジンへ自動伝達
- **player ratings API** (#948)、**D1 検索インデックスと `GET /api/v1/games/search`** (#923)
- 観戦時計の同期 (#947)、再接続時の record 保持 (#944) / clock 補償の上限 (#945)、
  DO 再起動後の cold rejoin fallback (#943)
- viewer API の R2 get N+1 並列化 (#921)、games-index backfill の並列化 (#929)
- CLOCK_PRESETS に per-preset max_moves (#942)、workers.dev / preview URL の無効化 (#957)

### Windows 対応

- ツール・テスト・ビルドの Windows 対応を一括修正 (#968, #969, #970, #971, #975, #977,
  #978, #981, #982)。`search_only_ab` の Windows PMC counting (ETW) は #995

### その他ツール

- compare_nodes にエンジン別ノード上限 (#941)、SPRT 直接対決集計の test 視点統一 (#934)、
  ONNX 使用バイナリの exit 時 abort 回避 (#926)、`--onnx-batch-size` 既定 1024 (#920, #922)、
  jsonl_to_psv の破損ログ耐性 (#965)

### rshogi-core (crates.io) / 互換性変更

- **rshogi-core 0.5.2 (crates.io)**: Linux で使用する `libc::NAME_MAX` が公開された
  `libc 0.2.186` を最小依存バージョンとして明示。既存の lockfile が古い `libc` を選択した
  consumer で 0.5.1 がコンパイルできない問題を修正。
- **rshogi-core 0.5.1 (crates.io)**: default の `edition-universal` をモデルヘッダー駆動の
  runtime-dimension構成へ変更。HalfKXの5 FT・3活性化と、LayerStacksの5 FT・任意次元・
  PSQT・full Threatを、次元ごとの固定editionを列挙せず読み込めるようにした。動的
  LayerStacksの差分更新性能を改善し、従来のPascalCase形式に加えて一般的なunderscore形式
  (`HalfKA_hm`等) のFTヘッダーも受理する。EffectBucketとThreat非fullプロファイルは未対応。
- **rshogi-core publish 規約の訂正**: v1.3.0 で追加した「engine の `vX.Y.Z` タグと同時に、
  そのタグから publish する」という規約を撤回。core 単独変更や engine 以外の変更だけを
  含む期間にも core を公開できるよう、core は engine release と独立して version bump・publish
  する。core 用の release tag は設けない。
- **rshogi-core 0.5.0 (crates.io)**: v1.3.0 で公開した 0.4.0 以降の core 変更を公開。
  `LayerStackBucketMode::KingRank9`、探索の修正・調整、NNUE changed-index 更新の高速化を含む。
  将来の NNUE architecture 追加を互換な 0.5.x update で行えるよう、公開 NNUE enum を
  `#[non_exhaustive]` に変更。
- **gensfen resume の互換性変更**: worker temp を永続 checkpoint として扱い、完了 `game_id` の
  欠番再実行、全 worker 成果物の result 境界復旧、既定毎対局 fsync、journal による冪等な複数成果物
  finalization、正常終了 worker 成果物の fail-closed 検証、final 長・staging 中 SHA-256・PSV/sidecar
  件数検査、fresh run の全 final path 上書き拒否、worker エラーの非ゼロ終了を追加。meta に native/USI
  実行ファイルと path-valued USI option を含む生成条件 fingerprint・内容 SHA-256 を記録する。従来の
  fingerprint/commit offset を持たない worker checkpoint は安全に復元できないため resume を拒否する。
  既存 temp は退避してから新規 run を開始する必要がある。
- **relabel_psv**: 処理完了時の stderr 統計を human-readable な1行から JSON 1行へ変更。

## v1.3.0 — 2026-07-11

v1.2.0 後の機能追加リリース。定跡 (opening book) 機構一式 — 新規クレート `rshogi-book`
と定跡の生成・評価・展開・逆伝播ツール群 — と、floodgate 運用のための観戦・戦績ツール
(kifu_player ライブ観戦 / live-mirror / floodgate_record)、入玉教師データ生成基盤
(gensfen 終局メタ + nyugyoku_gensfen / ek_testset / relabel_psv) が新規追加の中心。
NNUE は effect-bucket 特徴量 (推論側第一段階) と threat full-symdedup profile を追加。

`rshogi-core` 0.4.0 を crates.io へ publish した (2026-07-11)。publish 元ソースは
commit 411f7f33 = 本リリースタグの直前 commit で、タグとの差分は本 CHANGELOG 追記のみ。
過去記録の訂正 2 点: (1) v1.1.0 セクションは「0.3.0 → 0.4.0 として publish」と記載
しているが、実際は bump のみで crates.io への publish は行われておらず、0.4.0 の公開は
今回が初 (公開内容には v1.1.0〜本リリースの core 変更を含む)。(2) v1.2.0 の GitHub
Release ノートおよび release commit の「rshogi-core は v1.1.0 (0.4.0) から変更なし」は
誤りで、実際には v1.1.0→v1.2.0 でも core に変更が入っていた (バージョン番号を変更有無の
根拠にしていたことによる誤記)。冒頭の publish 規約はこれらの再発防止。

### 定跡 (opening book) 機構

- **rshogi-book クレート (Phase 1)** (#849): YANEURAOU-DB2016 形式の定跡 DB リーダと
  probe を新規追加。先後反転局面を単一エントリで共有する FlippedBook 対応。
  workspace 内クレート (crates.io へは publish しない)。
- **BookSelectValue** (#901): 評価値フィルタ生存候補から value 最大手を決定的に選択する
  USI オプションを追加 (同値は count 降順 → USI 昇順)。count 比例抽選が value 最高手を
  持ちながら劣る手を引く母集団バイアス (floodgate 実害あり) への対策。既定 false で
  既存挙動は不変。
- **BookEvalDiff の基準修正** (#892): 許容評価値差の基準を count 筆頭手でなく候補中の
  最大 value に変更。
- **定跡ツール群 (crates/tools)**:
  - `book_from_csa` (#868): CSA 棋譜コーパスから定跡 .db を生成。
  - `book_rescore` (#869, #870): 定跡 .db の各指し手に USI エンジン評価値または
    ONNX 静的評価値を付与 (journal/resume・work-stealing・決定性担保)。
  - `book_extend` (#902, #903): エンジン最善手が候補に無いノード (実測 39%) にのみ
    count=0 で bestmove を追加する展開パス。既存手は不変。--book/--out/--journal/
    --report 全ペアのパス衝突を拒否。
  - `book_backprop` (#900): 定跡 .db の評価値を negamax 逆伝播。既定 --merge min で
    下方向にのみ伝播し max 連鎖の上方バイアスを排除、千日手ループは SCC 縮約 +
    draw-value 下界の値反復で処理。
  - `book_kachi_label` (#905): (ノード, 指し手) ごとの入玉宣言決着率を棋譜コーパスから
    集計する政策層 sidecar (真値 .db と分離)。

### floodgate 運用・観戦ツール

- **kifu_player の観戦強化** (#847, #882, #887, #889, #890, #891): `--live` 追記監視
  (ライブ追従モード)・`--ratings` レート併記・`rate:`/`date:`/`sfen:` 検索・wdoor 形式
  CSA の評価値/消費時間読み取り・進行中対局の一覧表示・消費時間の秒表示など。
- **live-mirror** (#883, #904): wdoor 当日対局をローカルへミラーし kifu_player --live で
  観戦。`--push` は MONITOR2 broadcast を着手通知 (ドアベル) に、HTTP 公開 CSA を正本に
  使うハイブリッド構成で、評価値込みミラーを手単位遅延 (~1s) に短縮。TCP 断時は
  ポーリングへ自動フォールバック。
- **floodgate_record** (#877, #878, #879, #880): csa_client JSONL から 1 エンジンの
  戦績を集計。csa_client config 連動、`--fetch-ratings` による現在レート併記と
  鮮度キャッシュ・履歴記録、後手勝ち統計・負け/引分分離。
- **csa-client live_jsonl** (#884, #885): 対局中に JSONL へ手単位追記し自局を
  リアルタイム観戦 (kifu_player 連携)。rename リトライと失敗時の tmp パス明示。
- **運用スクリプト例・doc** (#886, #888, #871, #893): watch/stats/tui/rebuild スクリプト
  一式 (watch.ps1 込み)、floodgate config 完全サンプル、password の
  `<game_name>,<trip>` 形式の明記、rebuild_tools.sh の非ログインシェル対応。

### NNUE

- **effect-bucket 特徴量 (推論側第一段階)** (#907): 盤上駒の base index を物理マスの
  利き数バケットで拡張する特徴量 (`EffectBucket=` arch token、2x2/3x3 × kingfixed/
  kingbucketed config)。engine load (arch/dims/config 照合と mismatch reject)・
  full-refresh 評価・差分バケット更新・cross-repo golden dumper
  (`dump_effect_bucket_golden`) まで。accumulator は correctness 優先で常に full refresh
  (差分更新の NPS 最適化は次段階)。大 FT 対応で leb128 圧縮サイズ上限を 256MB → 2GiB に
  拡大。preset edition は 512/1024 幅の 2x2_kingfixed (#907) と 1024 幅の
  3x3_kingfixed (#908)。
- **threat full-symdedup profile (id 4)** (#899): profile 0 と同一 index 空間のまま、
  necessarily-mutual な cross-class 対称 edge の片側を列挙時に drop する compile-time
  profile。edition `…-1536x16x32-threat_symdedup` を追加。tatara 側と id/規則/index
  layout を一致させ、startpos golden で固定。
- **LayerStack size variant**: `3072x16x32` arch (#850)、preset edition
  `…-768x16x32-threat` (#863) を追加。

### 入玉教師データ生成基盤 (tools)

- **gensfen の終局メタ・来歴記録** (#906): 終局時の 27 点法点数・玉侵入・敵陣内駒数を
  JSONL result 行に記録 (裁定は不変)。random-multi-pv / random_move で PV1 以外を選んだ
  ply・手・score_gap_cp を diversions 配列に記録 (後段 deblunder 用)。
  `--emit-game-id-sidecar` で PSV レコードと 1:1 の game_id sidecar を出力 (#918)。
  native + LayerStacks (num_buckets>1) で `--progress-file` 未指定なら起動エラーにし、
  progress 重みゼロフォールバックのサイレント品質バグを修正。--resume 時はパスと
  内容 SHA-256 の両方を照合。
- **gensfen の教師ラベル裁定**: timeout・illegal_move・no_bestmove の対局を教師データから
  全局破棄し、result JSONL の `adopted` と終局理由別サマリで可視化。通常千日手と連続王手
  千日手を対局ループで裁定し、宣言勝ち局面を `move16=0` の PSV 終端局面として収録。
  MultiPV 乱択は評価値差の明示指定を必須化。
- **nyugyoku_gensfen** (#906): 入玉譜 manifest から玉の敵陣初侵入 ply にアンカーした
  開始局面集を抽出 (entry-40/-20/0/+20)。direct-mapped 固定サイズ dedup・partition 分割で
  数億局面規模でもピークメモリ入力非依存、checkpoint resume 対応。
- **ek_testset** (#909, #916): held-out floodgate 棋譜から入玉局面の評価テストセットを
  build し native NNUE で採点。DT (宣言真値: declaration_win を ground truth) と
  OC (勝敗較正: sign_acc / WDL cross-entropy / Brier / calibration) の 2 系統。
  draw を期待スコア 0.5 で算入、cp→勝率の `--scale` 既定は 600。全段 streaming。
- **relabel_psv** (#918): PSV の score を game_result 由来の飽和値へ上書きし勝敗信号
  ベース化 (λ=0 レシピでの弱評価の循環ラベル対策)。`--declaration-override` /
  `--deblunder` (game_id sidecar + diversions 来歴で乱択汚染対局を除外)。全体 streaming、
  入出力の同一実体 (symlink/hardlink 含む) を検出し原本破壊を防止。
- **eval_sfens** (#916): score_cp 列の追加と bin エントリポイントの復元。
- **core の公開 API 化** (#906): 宣言点数計算を `Position::entering_king_point_info`
  として公開し declaration_win と共有。progress 係数ローダーを core へ移動し
  usi / tools で共用。

### CSA server / client の修正

- **fischer 時計の修正** (#857〜#861): server 側 time_margin_ms を課金から外し deadline
  猶予のみに限定、client 側 btime 二重計上の解消と margin の fischer 適用、再接続時の
  台帳膨張退行の修正。
- **csa-server-workers**: cold-start の計時起点張り直しを廃止し幽霊 TimeUp を解消 +
  復元不能時の安全網 (#852/#854)、finalize の live-index delete を config 欠落に強く
  (#853/#855)、viewer 経路の DO/ライフサイクル欠陥 4 件を修正し観戦者へ評価値を配信
  (#856)、終局済み対局への spectate 初回応答と観戦 slot リーク修正 (#866)、live-orphan
  sweep の zombie 件数サマリ (#873)、結果コード契約マニフェスト + generate-and-compare
  テスト (#875)、短時間 Fischer プリセット fischer-60-5F (#851)。
- **csa-client**: floodgate へ送る PV コメントの欠落・破損を修正 (#896)。
- **csa-server-tcp**: send_line を write_all 1 回に統合 (アプリ層での分割送信を排除)
  (#897)。

### パフォーマンス / スケーラビリティ

- **rescore_psv: --search-depth / --engine のチャンクストリーミング化** (#910):
  全レコード load-all を解消しピークメモリを入力件数非依存に (100 万件チャンク方式)。
  エンジン死亡時は同一チャンク内で生存エンジンへ再割り当てし入力順を維持、全滅は
  エラー終了で部分出力を成功扱いしない。中断時の部分出力は入力の連続 prefix を保証。
  --threads 1 / 単一エンジンで旧実装と出力 bit 一致。
- **ek_testset / nyugyoku_gensfen / relabel_psv**: いずれも入力件数非依存のピーク
  メモリで設計 (上記参照)。

### その他 (fix / refactor / docs / ci)

- test(csa-client): mock USI engine 起因の flake 修正 — write/spawn fork の同一 lock
  直列化で ETXTBSY を解消 (#912)、info→bestmove 順序と終局レースの決定化 (#915)。
- ci: Test job のビルドで thin LTO を無効化しフルビルド 10m55s → 2m16s、push トリガーを
  main に限定 (#913)。worker-build の version 固定 (#872)。Security Audit
  RUSTSEC-2026-0204/0205 対応 (#898)。GitHub Actions グループ更新 (#848, #917)。
- refactor(tools): 進捗表示を tools::progress に共通化し book_rescore に進捗を追加
  (#876)。CSA replay を TUI 非依存の csa-replay feature に分離 (#909)。
- docs(tools): rescore_psv doc をユーザー導線中心に再編 (クイックスタート新設、実装詳細
  を internals へ分離) (#911)。nyugyoku_gensfen doc も同様の構成で追加 (#906)。

## v1.2.0 — 2026-07-03

v1.1.0 後の機能追加 + パフォーマンス改善リリース。教師データ品質パイプライン
(prep_hcpe / rescore_hcpe / teacher_labeler / yardstick_label・score) と棋譜レビュー用
TUI (kifu_player) が新規追加の中心。パフォーマンス面は rescore_psv / psv_to_hcpe3 の
教師データツール群で複数の高速化 (最大 ~30x) を実施。

### パフォーマンス改善

- **rescore_psv: ONNX 推論の複数セッション in-flight 多重化** (`--onnx-sessions`, #845):
  単一セッションでは H2D→compute→D2H が完全直列になり GPU アイドルが生じていた
  (nsys 実測: kernel/memcpy overlap 0ms, GPU idle 22%)。別 CUDA ストリームに multiplex
  する複数セッション供給に再構成。
  実測値: 208-213k pos/s → 237-242k pos/s (**+15%**)。GPU util 95% → 100%、消費電力
  548W → 575W (TGP 上限)。出力は sessions 数に依存せず bit 一致。
  (実測: RTX 5090 (native), TRT fp16, cached engine, 10M 局面 / commit bad207c2)

- **rescore_psv: 入力/出力 host バッファの CUDA pinned 化** (#812 相当 / 703cb185, 6bb066e5):
  pageable バッファでは `cudaMemcpyAsync` が pageable→pinned staging で実質同期化し、
  nsys で全処理の ~96% を占めていた。pinned 化で真の async 転送に変更。
  実測値 (2M records, batch1024, min-of-3): TensorRT FP16 132k → 167k pos/s (**+26%**) /
  CUDA EP FP32 45k → 54k pos/s (**+21%**)。出力バッファも同様に pinned 化 (#837)。
  (実測: RTX 5090 (WSL2) / commit 6bb066e5, 703cb185)

- **rescore_psv: ONNX producer の set_from_parts 化**（String 往復除去, #838）/
  **内部 NNUE 評価の parts 直接構築**（#815）: `unpack_sfen→String→set_sfen` の局面復元を
  `unpack_sfen_to_parts→set_from_parts` 直接構築に置換し per-record の文字列確保を排除。
  静的 NNUE 評価や producer 側の read/build 処理を大きく高速化した（出力は bit 一致を維持）。
  (commit 927863fb, 15d4273e)

- **psv_to_hcpe3: PSV→hcp 直接展開**（+ evalfix bake, #814）: convert ホットパスの
  `unpack_sfen→String→set_sfen→pack_position_hcp` 往復を排除し
  `unpack_sfen_to_parts→pack_hcp_from_parts` で直接 hcp 化。文字列往復除去により変換処理を
  大幅に高速化した（出力は bit 一致を維持）。(commit c58c59b5)

- **rescore_psv: dlshogi-ONNX 供給の GPU 推論パイプライン化**: CPU 前処理と GPU 推論を
  producer/consumer に分離しオーバーラップさせ、GPU アイドル区間を解消。
  実測値 (DL_suisho15b, BS=1024, 500k records): 60.6s → 52.2s (**-14%, pos/s +16%**)。
  GPU util 91.9% → 97.3%、boost clock 1695→1929 MHz を維持。
  (実測: RTX 3080 Ti / commit 74b7bd82)

- **threat 評価: find_usable_accumulator の遡及深さを runtime has_threat で可変化**:
  threat モデルと非 threat モデルとで最適な遡及深さが異なる非対称性を確認し、
  compile-time feature でなく runtime 分岐に変更。両モデルそれぞれで最適な深さを選択できる
  ようになった（accumulator 値は不変、bit-identical を確認）。

- **extract_bench_positions: streaming reservoir sampling 化**（メモリ入力非依存, #770）:
  全局面を Vec に蓄積してから層化サンプルする load-all 設計を Algorithm R の reservoir
  sampling に変更。ピークメモリ使用量を入力サイズに依存しない形に削減した（出力件数・
  sign_validation は旧設計と完全一致、同一 seed での決定性も維持）。

### 新機能

- **kifu_player: PSV / tournament JSONL 共通の棋譜プレイヤー TUI** (#839, #841, #842, #843):
  棋譜を盤面付きで再生・レビューする TUI を新規追加。その後 CSA 入力対応と派生指標での
  ソート・検索 (Tier1+2)、盤面/指し手表示のブラッシュアップを追加 PR で拡張。

- **教師データ品質パイプライン一式**: hcpe3 教師形式（各手に MultiPV soft policy, gensfen
  側 5a3ae197）、prep_hcpe（hcpe 教師の汚染除去・重複除去・shuffle・分割, b0f818ac）、
  共有ラベリングコア teacher_labeler + rescore_hcpe（intra-chunk resume 対応込み, ba27b160
  他）、ラベル品質「物差し」ハーネス yardstick_label/score（ONNX labeler モード・
  --capture-depths depth sweep・--spsa-params 対応込み, 37dcf9e7 他）、ベンチ局面
  ground truth ラベラー label_bench_positions / DL水匠リスコアラ label_bench_dl（#769,
  #772, #773）を新規追加。教師データの生成・清浄化・評価を一通りツール化。

- **NNUE: Threat 特徴量の拡張**: Threat cross-side profile (id10) 追加 + arch_str dims
  照合で load 堅牢化（cc032cdf）、threat profile step-attacker (slider attacker 除外,
  id3/33408) を engine に追加（7b8c5b34）。対応する preset edition
  (`edition-layerstacks-halfka_hm_merged-1024x16x32-threat`, #822) も追加。

- **NNUE: LayerStack size variant 追加**: `1024x16x32`（FT_OUT=1024, L1=16, L2=32,
  既存 const generic 流用のため inference kernel 追加なし）、`768x8x32`（#775, #776）
  の 2 size variant を追加。

- **ビルド: feature / edition 命名の de-abbreviate**: Cargo feature / preset edition 名
  から省略形 `ls-` / `ext` を排し自己説明的な名前へ移行（互換 alias なし、破壊的リネーム）。
  `ls-arch`→`layerstack-arch`、`ls-size-<dims>`→`layerstacks-<dims>`、
  `ls-ext-psqt`/`ls-ext-threat`→`nnue-psqt`/`nnue-threat`、
  `edition-ls-…`→`edition-layerstacks-…`。旧名を直接指定する build invocation は要更新。

- **tournament: per-engine `--engine-nodes`** を追加（zero-node 棄却・meta 記録込み）。

- **csa-client**: `--target` preset 接続先をカスタムドメインに変更、
  `analyze_selfplay` 互換 JSONL 出力を既定 ON 化 (#768)。

### その他 (fix / refactor / docs / ci)

- fix(csa-server): cold-start 復元後の turn alarm 誤発火・viewer キャッシュ 500 エラーを修正
  (#780, #798, 013b0d39)。
- fix(search): SE 探索爆発による fixed-depth 非終了バグを修正、rtime+depth の打ち切り予算
  除外。
- fix(nnue): AVX-512 ビルドで OUTPUT_DIM=8 の AffineTransform が誤 eval を返す不具合を修正
  (0c18dee9)。
- fix(tools): psv_to_hcpe3 の成り手 move16 変換バグ、hcpe3 policy 負け詰み符号バグ (#817)、
  floodgate URL/index 形式 rot 対応など多数の tools 側バグ修正。
- fix(deps): RUSTSEC-2026-0190 (anyhow), RUSTSEC-2026-0185 (quinn-proto) 対応。
- refactor(nnue): AffineTransform 重みレイアウト判定の一元化、LayerStack enum 整理。
- ci: GitHub Actions の commit SHA pin 化、NNUE wasm/SIMD (Intel SDE) runtime 検証 job 追加。
- build(tools): reqwest を rustls-tls 化し openssl-sys 依存を除去。
- docs: skills (教師データ一括変換・再評価、selfplay、edition-build)、csa-server/client
  運用ガイド、usi-perf-measure のハマりどころ追記など多数の doc 整備。

## v1.1.0 — 2026-06-02

v1.0.0 後の追加機能リリース。tatara 学習側の bucket 数可変化に追従し、tournament
ツールに動的制御を入れる等の運用改善が中心。同時に crates.io `rshogi-core` を
0.3.0 → 0.4.0 (semver minor bump) として publish。

### NNUE (#727 / #758, #757)

- **可変バケット数 LayerStack net 対応** (#758 / Issue #727): 学習側
  ([tatara](https://github.com/SH11235/tatara) の
  [ADR 2026-05-23 "LayerStack / progress のバケット数 (N) の可変化"](https://github.com/SH11235/tatara/blob/main/docs/decisions/2026-05-23-num-buckets-configurable.md))
  に追従し、`.bin` の新 layout を engine 側で読み込めるようにした。新 version
  `NNUE_VERSION_LAYERSTACK_NUM_BUCKETS` (`0x7AF32F21`) は `arch_str` 直後に
  `num_buckets: u32` field を持つ self-describing layout。`NNUE_VERSION_HALFKA`
  (`0x7AF32F20`) は引き続き暗黙 9 bucket の legacy compat path として load する。
  N の上限は `MAX_LAYER_STACK_BUCKETS = 16` (AVX-512 1 命令のレーン数と一致)。
  - PSQT 配列を `[i32; MAX_LAYER_STACK_BUCKETS]` 固定長 + runtime `psqt_num_buckets`
    に置き換え、SIMD path は AVX-512F (16-lane mask) / AVX2 (maskload × 2 chunk)
    / scalar fallback の三段構成で N 可変対応。
  - progress → bucket binning を `floor(sigmoid(sum) × N).clamp(0, N-1)` に
    一般化 (`progress_sum_to_bucket(sum, n)`)、N ごとの閾値を `OnceLock<Box<[f32]>>`
    で lazy 構築。
  - 非-LayerStack `NNUE_ARCHITECTURE` override で num_buckets-header net を
    読もうとした場合の早期 reject、`num_buckets > MAX` / `num_buckets == 0` の
    reject を `InvalidData` で明示。
  - NPS bench (9-bucket LayerStack + PSQT 配布 net、300k iter): 旧 9-bucket 固定
    SIMD 実装 1,169,473 evals/sec → 本リリース runtime mask SIMD 実装
    1,257,854 evals/sec、evaluate あたり 790.3 ns → 790.4 ns (退行無し)。
- **HalfKp LayerStack の玉 BonaPiece OOR panic 修正** (#757): `layerstacks-halfkp` edition
  で ply32 前後の局面探索中に玉 BonaPiece (`≥ FE_END`) が FT 差分更新の高速経路に
  流れて panic する不具合を修正。HalfKp の `append_active_indices` /
  `append_changed_indices` の玉除外と整合を取った。

### Tools

- **tournament 実行中の動的制御** (#765 / Issue #763): 対局中に `target_games`
  と worker `concurrency` を増減できる runtime command を追加。FIFO 制御で長時間
  実行中の試合構成を再計画できる。
- **jsonl ↔ psv 変換ツール `jsonl_to_psv`** (#764): 学習側
  ([tatara](https://github.com/SH11235/tatara)) が出力する jsonl 形式の学習データ
  を psv 形式 (gensfen 由来) に逆変換する片方向 converter を追加。

### Build / xtask

- **xtask で preset edition build と engines/ 配置を自動化** (#750 / Issue #738):
  `xtask build-engines` で複数 preset edition を順次ビルドし、`engines/<edition>/`
  配下に rename 配置するパイプラインを整備。
- **engines/ 命名規則を Edition 軸前提に本格化** (#752 / Issue #739):
  従来の flavor 軸を非採用とし、Edition 軸の preset feature set を一次元として
  命名・配置する方針に統一。
- **flavor 軸を非採用として retire** (#756): flavor 軸を成立させていた CFG/feature gate を
  物理削除。

### CSA Server / Workers

- `rshogi-csa-server` 系列のコメント整理 (#760, #761): 冗長コメントと local
  context 依存ワードを除去し、長期保守を見据えた文体に整える (機能変更無し)。

### License

- LICENSE ファイルを canonical な GPLv3 全文に更新、SPDX 表記を統一。

### Cargo.toml / 依存

- `rshogi-core` 0.3.0 → 0.4.0 (LayerStack bucket 数 API 変更を含む semver minor
  bump)。
- `rshogi-usi` の `rshogi-core` 依存 pin 0.3 → 0.4。

## v1.0.0 — 2026-05-24

GitHub 上初の正式リリース。USI engine としての対局動作 (floodgate / WCSC 系運用) が
安定稼働に到達した時点のスナップショット。同時に crates.io `rshogi-core` を
0.2.4 → 0.3.0 (semver minor bump、後述 API 変更を反映) として publish。

### 対応 NNUE アーキテクチャ

LayerStacks (LS, tatara 学習形式) と HalfKX (Simple-arch, suisho5 互換) の 2 系統に対応。

**LayerStacks 系**

- Feature Transformer 5 種類:
  - HalfKP
  - HalfKaSplit / HalfKaMerged
  - HalfKaHmSplit / HalfKaHmMerged
- L1 サイズ 4 構成:
  - 1536×16×32 / 1536×32×32 / 768×16×32 / 512×16×32
- 活性化: CReLU / SCReLU / Pairwise
- 拡張: PSQT (Piece-Square Table accumulator) / Threat (HandThreat 特徴量)
- バケット選択: `progress8kpabs` mode (YaneuraOu 互換 `progress.bin` で 8 buckets を選択。
  LS 自体は 9-bucket バンク構造で、bucket8 は現状 mode で未使用)
- preset edition feature でビルド構成を切替 (`edition-universal` / `edition-layerstacks` /
  `edition-layerstacks-{ft}-{L1}-{ext}` 等)

**HalfKX 系 (Simple-arch)**

- 5 種類の feature set: HalfKP / HalfKaSplit / HalfKaMerged / HalfKaHmSplit /
  HalfKaHmMerged
- 活性化: CReLU / SCReLU / Pairwise
- 主な L1 サイズ: 256 / 512 / 1024 / 1536
- AVX-512BW SIMD パス対応 (FT 差分更新)

**運用機能**

- プロセス間 NNUE 重み共有メモリ: 多プロセス対局時の PSS メモリを 8 プロセスで
  3780 → 2276 MB に削減
- USI オプション `EvalFile` / `FV_SCALE` / `NNUE_ARCHITECTURE` 等で実行時に切替

### 主要 engine 機能

- **探索**: Stockfish 13 系統のアルゴリズム移植 (PVS, LMR, LMP, null-move, ProbCut,
  IID, SE, history heuristics, multi-cut, futility, razoring 等)
- **TT (transposition table)**: 16-bit key、cluster-based、generation-aware
  (YaneuraOu 一致)
- **mate_1ply**: 1 手詰めの高速判定
- TT cutoff quiet bonus / small ProbCut beta が SPSA でチューニング可能
- **NNUE 評価**: 上記 NNUE アーキテクチャによる局面評価
- **incremental update + Finny Tables**: 差分更新 + KP-abs cache + PSQT cache
- **時間管理**: byoyomi / inc / time control 各種、ponder 対応 (`PonderhitHandle`)
- **WASM/WASI ターゲット対応**: SIMD128 SCReLU 実装

### CSA Server (rshogi-csa-server / rshogi-csa-server-tcp / rshogi-csa-server-workers)

- floodgate 互換 CSA protocol 実装
- 平手 / 駒落ち (初期局面パターン) / Buoy 対局 / 観戦
- 重複ログイン制御 / LOGIN handle whitelist (security hardening 済)
- x1 拡張コマンド: VERSION / HELP / WHO / LIST / SHOW
- 2 deployment target: TCP daemon / Cloudflare Workers (WASM, Durable Objects)
- Workers 側は Pulumi で IaC 化 (Cloudflare 側設定、cron 監視 Worker)

### Tools (crates/tools)

- **tournament**: USI engine 同士の対局、複数 engine 同時比較
- **analyze_selfplay**: tournament 結果から SPRT 含む post-hoc 解析
- **spsa**: SPSA 自動チューニング (本リリース内で fishtest 整合 v4 改修済)
- **bench_nnue_eval**: NNUE 推論の throughput bench
- **verify_nnue_accumulator**: refresh vs differential update 一致テスト
- **dump_psqt_stats**: quantised.bin の PSQT 統計ダンプ
- **eval_sfens**: SFEN テキストから LayerStacks NNUE で局面評価
- **gensfen / pack_to_psv / psv_to_jsonl / rescore_psv 系**: 教師局面生成と
  packed SFEN フォーマット I/O

### rshogi-core 0.3.0 (crates.io)

0.2.4 以降の public API 変更を集約。0.x 系列の minor bump として breaking change を
含む (crates.io 上の外部 user 想定はゼロのため安全に minor bump で処理)。

#### Breaking changes (API)

- **PascalCase 命名統一** (#729 / #730 / #731 / #732):
  FeatureSet enum / 関連型 alias / 構造体名 / ファイル名 / ディレクトリ名を PascalCase
  に統一。旧 alias (`parse_feature_set_from_arch` 経由) は受理可能で arch 文字列レベル
  の後方互換は維持。
- **Atomic feature の Edition 軸再編** (#736 / #741):
  旧 `feature-*` 系 atomic feature を Edition 軸の命名規則 ([`docs/build.md`](docs/build.md))
  に沿って再編。
  `edition-universal` / `edition-layerstacks` / `edition-layerstacks-{ft}-{L1}-{ext}` / `edition-halfkp-crelu`
  などの preset を使う運用に変更。`layerstack-arch` の意味論も再定義。
- **LayerStack network の FT generic 化** (#745):
  `NetworkLayerStacks` に FT type parameter を追加し、`LsNetByFt<FT>` で L1 軸 dispatch
  する 2-tier enum に再構成。
- **AccumulatorStackVariant の cfg gate** (#744):
  HalfKX specific preset の workaround を撤去し、active feature で variant を制御。
- **LS dispatch macro 共通化** (#749):
  `rshogi_core::nnue::ls_dispatch_ft_size!` を `#[macro_export]` で公開。tools 3 binary
  の dispatch macro を統合し、5 FT × 4 L1 の更新ポイントを 1 箇所に集約。
  同時に `#[allow(unreachable_patterns)]` 5 箇所を cfg-gated fallback に置換 (#747)。

#### 機能追加 (API)

- HalfKaMerged / HalfKaHmSplit feature set を engine に追加 (#719)
- Simple-arch 5 feature set に SCReLU / Pairwise 活性化を追加 (#721)
- arch 文字列を構造マーカで bucket-less / LayerStacks / 活性化検出 (#717)
- NNUE 重みのプロセス間共有メモリを実装 (#714)
- Finny Tables (AccCacheEntry) に PSQT accumulator を追加 (#705)
- `dump_psqt_stats` ツール (#696)
- `add/sub_psqt_weights` を SIMD 化 (NPS +3.0%) (#687)
- Threat / HandThreat 特徴量と LayerStacks 周辺改修 (#466)
- `NNUE_ARCHITECTURE` USI オプション (#437)
- PSQT ショートカット推論対応 (#436)
- `PonderhitHandle`: clone-able な ponderhit signal API (#589)

#### バグ修正

- Simple-arch SCReLU 推論の 2 バグを修正 (#723)
- `l1_sqr_clipped_relu_activation` の AVX2 i32 乗算オーバーフロー修正 (#416)
  — NNUE 評価値が崩れる重大バグ
- A-15 King 開き王手でクラッシュするバグ修正 (#432)

#### Performance

- Simple-arch FT 差分更新の sub+add 融合 fast path (#725)
- Simple-arch FT に AVX-512BW SIMD パスを追加 (#726)
- LS dispatch 経路の dead-code 検出最適化

---

### spsa CLI (v3 → v4, fishtest 整合)

fishtest 主リファレンス (`server/fishtest/spsa_handler.py` / `worker/games.py`) と
整合させる v4 改修。「パラメータは動くが棋力が下がる」報告の根本対応として SPSA
アルゴリズムの 4 つの中核バグを修正。

#### Breaking changes (CLI)

- **`--total-pairs N` (新, 必須)**: SPSA 全体の game pair 数 (= fishtest `num_iter`)。
  `total_games = 2 × N`。
- **`--batch-pairs B` (新, 既定 8)**: 1 batch あたりの game pair 数。1 batch 内で同 flip
  ベクトルで `2B` 局を消化し、batch 末で θ を 1 回更新する (k は `+= B`、fishtest
  worker の `iter += game_pairs` と等価)。
- **`--iterations` / `--games-per-iteration` (deprecated)**: 併用すると warning + 自動
  換算 (`total_pairs = gpi × iters / 2`, `batch_pairs = gpi / 2`) で 1 リリース猶予。
- **`--seeds` (削除)** / **`--parallel-seeds` (削除)**: hard error で停止する。
  multi-seed の探索は **`--seed` を変えた独立 run dir** を並列実行する運用に置き換え。
- **`--stats-aggregate-csv` / `--no-stats-aggregate-csv` (削除)**: clap で unknown
  argument エラー。複数 run の比較は外部スクリプト (pandas/awk で
  `runs/spsa_seed*/stats.csv` を concat) で行う。
- **`--seed S` (維持)**: 単一 base_seed の挙動は同じ。SPSA の RNG stream は seed と
  batch index から決定論的に生成。

#### Breaking changes (format / CSV)

- **`meta.json` `format_version` v3 → v4**: 新フィールド `total_pairs` / `batch_pairs`
  / `completed_pairs` を追加。
- **v3 silent migration**: `format_version=3` の meta は warning を出して自動 migrate
  する (`completed_iterations × batch_pairs` で `completed_pairs` を再構築)。multi-seed
  run / 奇数 `games_per_iteration` の v3 meta は schema 上自動検出できないため、最終値
  を新 run の canonical として再投入する (`crates/tools/docs/spsa_runbook.md` §10.7 参照)。
- **`stats.csv` 列変更**:
  - 撤去: `seed`
  - rename: `games` → `batch_pairs` (値の意味も「game 数」から「game pair 数」)
  - 1 batch = 1 行 (v3 までは 1 iter あたり seed 数の行が出ていた)
- **`stats_aggregate.csv` (撤去)**: 自動生成されない。
- **`state.params` / `final.params` / `values.csv` の int 値**: `42` 形式から
  `42.000000` 形式に変更。θ 内部状態を f64 のまま保持するため (v3 までの resume 経由で
  小数部が消える退行を解消)。parser は f64 なので互換あり。

#### 主要バグ修正 (SPSA)

- **B-1 paired antithetic**: pair 内 2 局で同じ start_pos を共有し、`plus_is_black` のみ
  反転。v3 では pair 内で別 start_pos を抽選していたため開局選択ノイズが完全には相殺
  されていなかった。
- **B-2 1 batch = 1 update**: 1 batch で同 flip ベクトル + 同 plus/minus 値を使い、
  batch 末で θ を 1 回更新。schedule の k 軸を「累積 game pair 数」に再定義。
- **B-3 stochastic rounding + RNG stream 分離**: is_int 型 SPSA param の θ 内部状態を
  f64 のまま保持し、engine 送信時のみ `floor(v + U(0,1))` で確率的丸め。clamp → round
  → 再 clamp で範囲外滑り込みを吸収。RNG stream を flip / rounding / startpos 用に
  salt XOR で分離。**棋力低下の主因への根本対応**。
- **B-4 ponder=off / NetworkDelay=0 強制**: 既存実装で固定済み (確認のみ)。
- **B-5 multi-seed 機能の全廃**: `SeedRunContext` / `SeedGameStats` /
  `AggregateIterationStats` / `stats_aggregate.csv` / `resolve_seeds` /
  `mean_and_variance` / `panic_payload_to_string` を削除。

#### 関連 PR (spsa v4)

- `feat(spsa)!: fishtest 整合の v4 改修 (paired antithetic / stochastic rounding / multi-seed 撤去)` (#604)

### tournament CLI / spsa CLI (2026-04 系)

#### tournament

- `--engine-usi-option` はデフォルトで共通 `--usi-option` にマージし、同じキーは engine
  個別指定が上書きするように変更。旧挙動の完全置換が必要な場合は
  `--strict-engine-usi-option` を指定する。
- engine read timeout 時に、EvalFile 未指定・NNUE 読み込み遅延・isready 中の panic を
  疑うヒントと、取得できた engine stderr の直近行を出すようにした。

#### spsa (safety / observability series)

- `--params <path>` を完全削除 (deprecation alias なし)。代替は `--run-dir <dir>`。
  run-dir 配下に固定レイアウトで派生ファイルを配置する (#579)
- `--init-from` の暗黙スキップを禁止。既存 state がある状態で `--init-from` を指定すると
  `--resume` または `--force-init` が必須 (#576)
- `meta.json` format_version を 3 に bump。旧形式の meta は再開不可 (#576)
- 起動時に `=== SPSA Startup Summary ===` を stderr に出力 (init mode と active params
  上位 5 件を確認できる) (#577)
- `iter 0 snapshot` を `values.csv` に記録するように変更 (#577)
- `rshogi_to_yo_params`: rshogi default 値の混入を 95% 一致閾値で検知し warn/error。
  `--allow-rshogi-defaults` / `--strict-rshogi-defaults` を新設 (#578)
- `<run-dir>/.lock` で同 run-dir の二重起動を排他制御。残留 lock は `--force-unlock` で
  削除 (#580)
- 既存 state.params + フラグなし起動を bail に変更。canonical なしで既存 state を起点
  にしたい場合は `--use-existing-state-as-init` を明示指定 (silent fresh start は事故の
  温床だったため) (#580)
- `meta.json` format_version 3 → 4。`current_params_sha256` を追加し、resume 時に
  on-disk state.params の hash と meta が一致しなければ bail (#580)
- SPSA 正常完了時に `<run-dir>/final.params` を atomic に書き出し。`tune.py apply` には
  `state.params` ではなく `final.params` を渡すこと (#580)

#### ファイル名 / パスの移行表

| 旧 | 新 (run-dir 直下) |
|---|---|
| `<run>/tuned.params` | `<run>/state.params` |
| `<run>/tuned.params.meta.json` | `<run>/meta.json` |
| `<run>/tuned.params.values.csv` | `<run>/values.csv` |
| `<run>/tuned.params.stats.csv` | `<run>/stats.csv` |
| `<run>/tuned.params.stats_aggregate.csv` | `<run>/stats_aggregate.csv` |

#### CLI 移行表

| 旧 | 新 |
|---|---|
| `spsa --params RUN/tuned.params --init-from CANON ...` | `spsa --run-dir RUN --init-from CANON ...` |
| (resume) `spsa --params RUN/tuned.params --resume ...` | `spsa --run-dir RUN --resume ...` |
| (やり直し) `rm -rf RUN && spsa --params ... --init-from ...` | `spsa --run-dir RUN --init-from CANON --force-init ...` |

#### 移行チェックリスト

既存運用スクリプトをこのリポジトリ外で持っているなら、以下のパターンを grep:

```bash
rg 'tuned\.params|--params |\.values\.csv|\.stats\.csv|\.stats_aggregate\.csv|\.meta\.json'
```

```bash
rg '\-\-seeds\b|\-\-parallel\-seeds|\-\-games\-per\-iteration|\-\-iterations |stats_aggregate\.csv|stats-aggregate-csv'
```

旧 run dir からの継続は不可 (`tuned.params` は新 run の `--init-from` に渡し fresh
start で seed として再利用する。詳細は `crates/tools/docs/spsa_runbook.md` §10.7 参照)。

#### 関連 PR (spsa safety / observability)

- #576 — safety core (state machine, force-init, meta v3, atomic I/O)
- #577 — observability (iter 0, startup summary, stderr 統一)
- #578 — `rshogi_to_yo_params` の default 検知
- #579 — `--params` 廃止 + `--run-dir` 採用 + ドキュメント整理
- #580 — checkpoint safety (lock + state hash + use-existing 明示化 + final.params)
- #581 — runbook §10.7 命名整理 + run-dir integration test (fake USI engine)

---

### Archive tag (release ではない)

- `archive/nnue-unadopted-features-20260415` — 採用しなかった NNUE 実験を保管する archive。
  release tag ではない。
