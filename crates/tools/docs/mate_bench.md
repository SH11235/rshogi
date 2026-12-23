# mate_bench — 局面集で詰み探索の正解数と速さを測る

USI の `go mate` と同じ df-pn 詰み探索（`rshogi_core::mate::dfpn`）で局面集を解き、判定の内訳・探索量・時間を集計します。同じ問題を使って探索の改良前後を比べられます。

## クイックスタート

```bash
# 詰将棋の局面集 (最短 11 手で詰む問題) から 1000 行おきに選んで解き、正解と照合する
cargo run --release -p tools --bin mate_bench -- \
  --input $SHOGI_DATA/tsume/yaneuraou-2020/mate11.sfen \
  --stride 1000 --offset 0 --expect-mate-len 11 \
  --nodes 1000000 --jobs 8 --out mate11.tsv
```

時間を比べるときは `--jobs 1` にします。ノード数を再現するには、同じ局面・ノード予算・探索設定で `--threads 1 --time-ms 0` を指定します。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | 1 行 1 局面の SFEN。タブの後に作意手数を付けられる |
| `--stride N` | `1` | 有効な行から選ぶ間隔（1 以上） |
| `--offset N` | `0` | 選び始める位置（0 以上、`--stride` 未満） |
| `--limit N` | `0` | 反転局面を含む問題数の上限（0 は無制限） |
| `--flip` | off | 手番を反転した局面も解く。手番側が王手されているときは反転しない |
| `--nodes N` | `0` | 1 局面の全探索スレッドの合計に対する上限（0 は無制限）。並列時は最大でスレッド数 × 1,024 ノード超過することがある |
| `--time-ms N` | `0` | 1 局面の時間の上限（ミリ秒、0 は無制限） |
| `--hash-mb N` | `64` | 並列に解く局面ごとの置換表の大きさ（MiB） |
| `--mode MODE` | `Power` | 探索の進め方。`Speed`・`Power`（USI の `MateMode`） |
| `--shortest MODE` | — | 手順の求め方。`tsume`・`all`・`estimate`（USI の `MateShortest`） |
| `--recapturable-futile` | off | 受け方が取り返せる合駒も、取った駒を戻した局面の詰み手数が合駒以外の応手より延びなければ無駄合いとする（USI の `MateRecapturableFutile`）。`--shortest` の `tsume`・`estimate` が必要 |
| `--expect-mate-len N` | — | 正解の詰み手数。入力行の手数を優先する |
| `--jobs N` | `1` | 同時に解く局面数（0 も 1 として扱う） |
| `--threads N` | `1` | 1 局面を解くスレッド数（0 も 1 として扱う） |
| `--check-leftover N` | — | 変長駒余りを調べる応手ごとのノード数（0 は無制限）。`--shortest tsume` が必要 |
| `--stages` | off | 最短手順を求め終わるまでの段ごとのノード数と時間を TSV に足す。`--shortest` と `--out` が必要 |
| `--out PATH` | — | 局面別の TSV。入力と同じファイルは指定できない。出力先自体がシンボリックリンクの場合も拒否する |

## 実戦の詰めろと作品の作意を調べる

空行と `#` で始まる行は飛ばし、先頭の `sfen ` は取り除きます。有効な行を 0 から数え、`index % stride == offset` の行を選びます。同じ間隔で開始位置を変えると、調整用と評価用を重ならないように分けられます。

```bash
# 実戦局面を手番そのままと、手番を反転した局面 (詰めろ判定の使い方) の両方で解く
cargo run --release -p tools --bin mate_bench -- \
  --input positions.sfen --flip --time-ms 1000 --out real.tsv

# 作品集 (各行 `<SFEN><TAB><作意手数>`) を最短手順モードで解き、作意手数と照合する
cargo run --release -p tools --bin mate_bench -- \
  --input works.tsv --shortest tsume --time-ms 60000 --out works-result.tsv
```

通常は詰みの有無を速く調べるので、手順が最短とは限りません。手順を比べるときは `--shortest` を指定します。詳しい規則は rshogi-usi の README の「最短手順」を参照してください。

| 値 | 手順の選び方 |
|---|---|
| `tsume` | 攻め方は最短、受け方は最長。無駄合いを数えず、同手数なら駒余りを避ける |
| `all` | 合駒をすべて応手に含めて最短手順を求める |
| `estimate` | `tsume` と同じ数え方で作意を速く推定する。最短の証明はしない |

## 変長駒余りを調べる

`--shortest tsume` の手順が駒余りで終わるときは、`--check-leftover` を追加できます。最長の手順が駒余りなら、駒余りの無い短い手順を作意とする慣習で答えが変わりうる箇所を探します。

手順上の受け方が別の応手を選ぶと短く詰み、そこからの正解手順が駒余りなしで終わる場合に候補とします。無駄合いは除きます。候補の先でさらに応手を選び直す変化は調べないので、この慣習での正解の証明にはなりません。

調査全体は `--nodes`・`--time-ms` で打ち切り、そこまでの候補を出します。この調査分は解答の `nodes`・`micros` に含みません。

## 結果の読み方

`unknown` は判定できなかった局面で、誤りには数えません。正解がある局面で不詰・非対応が 1 件でもあると、誤りとして終了コード 1 を返します。正解より短い手順は、不成の見落としなどで問題側の正解が誤っている可能性もあるため「要確認」です。`--shortest` では無駄合いの判定の違いなどで正解より長くなる手順も「要確認」です。

標準出力で次の値を確認できます。

- 結果の内訳 (`mate` / `nomate` / `unknown` / `unsupported`)。`unsupported` は受け方の玉が無い局面と、手番でない側が王手されている局面 (攻め方の玉が無い詰将棋は解く)
- ノード数の合計と、全 job 合計の knps（千ノード/秒）
- 判定できた局面 (`mate` / `nomate`) のノード数と時間 (μs) について、中央値・90%点・99%点は対数ヒストグラム (1 オクターブを 8 区間) の区間上端で近似し、最大値は実測値を表示します
- ノード予算 (1,000 / 10,000 / 100,000 / 1,000,000 / 10,000,000) ごとの判定できた局面数
- 正解の詰み手数の分かっている局面があれば、正解との照合 (誤り・正解より短い・`--shortest` では正解より長い・正解と同じ手数の数) と、誤り・要確認の局面と手順 (合わせて先頭 50 件)。`--flip` で反転した局面は正解の手数を持ちません

`--out` には入力順に次の列を書きます。

| 列 | 内容 |
|---|---|
| `sfen` | 解いた局面 (反転局面は反転後の SFEN) |
| `result` | `mate` / `nomate` / `unknown` / `unsupported` |
| `pv_len` | 詰み手順の手数 (詰み以外は 0) |
| `nodes` | 探索したノード数 (詰み手順の復元を含む) |
| `micros` | 解くのにかかった時間 (μs) |
| `pv` | 詰み手順 (USI 表記、空白区切り) |
| `expect_len` | 正解の詰み手数 (無ければ空) |
| `leftover` | `--check-leftover` のときだけ。変長駒余りの候補を `手順の添字:応手:手数` (添字は 0 始まり、手数はその応手を選んだときの手順全体の手数) のカンマ区切りで。駒余りなしで終わる手順と候補の無い手順は空 |
| `leftover_unchecked` | `--check-leftover` のときだけ。応手ごとの予算で調べきれなかった応手の数 (詰み以外の局面は空) |
| `leftover_complete` | `--check-leftover` のときだけ。`--nodes` `--time-ms` で打ち切らずに手順の終わりまで調べたら `true` (詰み以外の局面は空) |
| `proven_nodes` `proven_ms` | `--stages` のときだけ。最初に詰みを証明した時点までのノード数と時間 (ミリ秒) |
| `estimated_len` `estimated_nodes` `estimated_ms` | `--stages` のときだけ。推定した手順の手数と、推定し終えた時点 (`--shortest tsume` だけ) |
| `bounded_len` `bounded_nodes` `bounded_ms` | `--stages` のときだけ。推定した手順の手数以内で詰むと証明した手数と、最初に証明した時点 (`--shortest estimate` では空) |

段の列はどれも解き始めからの累計で、届かなかった段は空です。`nodes` と `bounded_nodes` の差が、さらに短い詰みの探索・それより短く詰まないことの証明・手順の選択に使った分です (制限で打ち切った局面では、そこまでの分)。推定した手順で詰むと証明できず、最短とも確かめられなかった局面と、`--shortest all` で最短と確かめられなかった局面では、`bounded` の列に最後の時点が入ります。最短の証明が重い長編は、`--nodes` で打ち切って途中の段だけを比べられます。

```bash
# 1 局面を 2 億ノードまで解き、推定の手数とそこまでのノード数を見る
cargo run --release -p tools --bin mate_bench -- \
  --input works.tsv --limit 1 --shortest tsume --nodes 200000000 --hash-mb 1024 \
  --stages --out stages.tsv
```

## 並列処理とメモリ

局面ごとに別の置換表を持ち、同じ局面を解くスレッドで共有します。最初の 1 万ノードは 1 スレッドで解きます。`--threads` が 2 以上だと処理の進み具合でノード数が変わります。`--jobs` × `--threads` が CPU のスレッド数を超えると遅くなります。

入力を読みながら解き、処理中と書き出し待ちの局面は合わせて `jobs × 64` 件まで保持します。メモリは入力局面数に依存しません。

## wasm で測る

ブラウザに組み込むとき (wasm) の速さは、rshogi-core の example `mate_bench_wasm` を WASI 向けにビルドして
Node.js 20 以降 (V8。Chromium と同じエンジン) で動かして測ります。`mate_bench` は wasm にビルドできない依存 (tokio) を
持つため、rshogi-core だけに依存する 1 スレッドの最小版を別に用意しています。局面の選び方 (`--stride` `--offset`
`--limit` `--flip`、行末の `<TAB><作意手数>` は読めることだけ確かめて使わない) と `--nodes` `--hash-mb` `--mode` `--shortest` は `mate_bench` と同じです。
時間の上限・分位点・正解との照合はありません。

```bash
# rshogi のリポジトリの直下で
rustup target add wasm32-wasip1
cargo build --release -p rshogi-core --example mate_bench_wasm --target wasm32-wasip1

# wasm から見えるのはカレントディレクトリだけなので、局面集のあるディレクトリで相対パスを渡す
cd $SHOGI_DATA/tsume
node /path/to/rshogi/scripts/run_wasi.mjs \
  /path/to/rshogi/target/wasm32-wasip1/release/examples/mate_bench_wasm.wasm \
  --input yaneuraou-2020/mate11.sfen --stride 1000 --nodes 2000000 --out mate11-wasm.tsv
```

- 出力は `局面` と `nodes` の 2 行と、`--out` の TSV (`sfen` `result` `pv_len` `nodes` `micros` `pv`) です。
  同じ局面で `--nodes`・`--hash-mb`・`--mode`・`--shortest` をそろえ、native 側を `--threads 1 --time-ms 0` にすると、ノード数・判定・手順は native の `mate_bench` と一致します
  （wasm の再帰上限で探索が打ち切られる場合を除きます。その場合は判定も変わることがあります）。
- `--out` は存在しないファイルにしてください (wasm ではパスの別名を見分けられないので、入力を上書きしないよう既存のファイルには書かない)。
- 引数の誤りは終了コード 2、実行中の失敗は 1 です (それまでの局面の TSV は残る)。

探索は手数ごとに再帰するので、wasm ではスタックが 2 種類要ります。 wasm のメモリ上のスタック (Rust の既定 1 MB) と、
実行エンジンの呼び出しスタック (Node.js のメインスレッドはおよそ 1 MB、Chromium の Worker はおよそ 770 KB) です。
線形メモリ上のスタックは 1 手あたり約 160 byte が目安です。実測では 1 手あたり最大 192 byte に加え、無駄合い判定の入れ子 1 段あたり最大 352 byte（別ビルドでは 656 byte）を使いました。実行エンジンの呼び出しスタックはビルドによって 1 手あたり約 340〜400 byte を使います。
入れ子の呼び出しを含む再帰枠の上限は wasm で 1024、native で 2048 です。これにより wasm の呼び出しスタックの使用量を約 400 KB 以下に抑えます。
探索深さの上限は初期状態でこの枠数から 3 を引いた値で、入れ子の探索ではさらに小さくなります。
呼び出しスタックが足りないと `RangeError: Maximum call stack size exceeded`
で探索が止まります (`node --stack-size=<KB>` で上限を変えて確かめられる)。wasm のメモリ上のスタックが足りないと
`RuntimeError: memory access out of bounds` で止まります (リンカの `-zstack-size=<byte>` で大きさを変えて確かめられる)。
最短手順モード (`--shortest`) では、手順を選ぶ再帰と、`tsume` の無駄合いの判定で別の局面を入れ子に解く分だけ、
どちらのスタックも多く使います。
