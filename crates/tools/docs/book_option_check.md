# book_option_check

`book_option_check` は、対局で使う定跡とエンジンの定跡オプションの組み合わせを配備の前に検査するツールです。定跡の全局面を、エンジンの probe と同じ絞り込み (合法性・`BookDepthLimit`・評価値の下限と差・`BookSelectValue`・`NarrowBook`・`ConsiderBookMoveCount`) で引き、次の 2 つを数えて局面の例を出します。

- **発動しない局面**: 定跡に合法な手があるのに、設定のせいで 1 手も選ばれない局面。値が全部 `BookEval*Limit` より低い、筆頭手の depth が `BookDepthLimit` に届かない、など。
- **過去の局面へ戻る手を選びうる局面**: probe は、指すと直近の局面へ戻る定跡手のうち値が千日手の値 (`DrawValueBlack` / `DrawValueWhite`) より良い手を外します。値が千日手の値以下の手は外さないので、局面が戻っても同じ手を指して千日手へ向かいます。千日手になるかは対局の手順で決まるので、選ばれうる手の値と手番の千日手の値の比較で数えます。

この 2 つを問題 (終了コード 1) に数えるのは、`--own-book` で指定した `book_mine master export` の書き出しで引いた局面だけです。書き出しは手ごとの値を持たず (main・alt は一律 100、bench・record は −30000)、上の 2 つは設定の事故です。値のある定跡では、下限で手を外すのも、値が千日手の値以下の手を戻っても指すのも設計どおりの選択なので、件数を `info:` の行に出すだけにします。

`IgnoreBookPly=false` のときに手数 0 で書かれた局面 (対局の局面の手数は 1 から数えるので引けない) は、どの定跡でも問題に数えます。問題が 1 つでもあれば終了コード 1、無ければ 0、入力の誤りは 2 です。付け忘れで書き出しの定跡の事故を見逃さないよう、`--own-book` と `--no-own-book` のどちらも無ければ終了コード 2 のエラーにします。

## 使い方

```bash
cargo run -p tools --release --bin book_option_check -- \
  --book book/book.db \
  --own-book book/book-000.db \
  --csa-config csa_client.toml \
  --option DrawValueBlack=-50 --option DrawValueWhite=50
```

| オプション | 既定値 | 説明 |
|---|---:|---|
| `--book <PATH>` | 必須 | エンジンの `BookDir` と `BookFile` を合わせたパス。優先定跡 (`<名前>-000.db` 等) もエンジンと同じ順に読み、同じ順で引く |
| `--own-book <PATH>` | `--no-own-book` が無ければ必須 | 引く順の定跡のうち、`book_mine master export` の書き出し (複数可)。引く順に無いパスはエラー。指定しない定跡は値のある定跡として扱う |
| `--no-own-book` | なし | 書き出しの定跡を使わず、値のある定跡だけを検査する。`--own-book` とは併用できない |
| `--csa-config <PATH>` | なし | csa_client の設定ファイル。`[engine.options]` を csa_client がエンジンへ送るのと同じ文字列 (`200.0` は `200`) で読む |
| `--option <NAME=VALUE>` | なし | USI のオプション。`--csa-config` の後に当てる (複数可) |
| `--examples <N>` | 5 | 項目ごとに出す局面の例の数 |

設定はエンジンの起動時の既定値から始め、`--csa-config`、`--option` の順に当てます。読むオプションは `USI_OwnBook`・`IgnoreBookPly`・`FlippedBook`・`BookMoves`・`BookEvalDiff`・`BookEvalBlackDiff`・`BookEvalWhiteDiff`・`BookEvalBlackLimit`・`BookEvalWhiteLimit`・`BookDepthLimit`・`BookDepthBlackLimit`・`BookDepthWhiteLimit`・`BookSelectValue`・`BookValueTieBreak`・`NarrowBook`・`ConsiderBookMoveCount`・`DrawValueBlack`・`DrawValueWhite` で、解釈はエンジンの `setoption` と同じです。値が読めないオプションはエラーにします。それ以外の名前は無視します。`USI_OwnBook=false` または `BookMoves=0` は実戦の初手から定跡を使わない設定として問題にします。定跡ファイルの手数が 0 でも同じです。エンジンの実行ファイルの隣の `engine_options.txt` で固定したオプションは読まないので、使っているなら同じ値を `--option` で渡します。

同じ局面 (エンジンが引くキーが同じ局面) が複数の定跡や複数の行にあっても 1 回だけ数え、エンジンが引く定跡 (引く順で最初に載っている定跡) の役割で判定します。`FlippedBook=true` なら、各局面を反転した局面もエンジンが反転して引くときに数え、反転した局面の手番の下限と千日手の値で判定します。

## 出力

```text
settings: USI_OwnBook=true IgnoreBookPly=true FlippedBook=false BookMoves=200 BookSelectValue=true BookValueTieBreak=count ...
book: book/book-000.db (own)
book: book/book.ybb (valued, .ybb, positions are not listed)
positions: 1000
flipped lookups: 0
fired: 990
no legal book moves: 0
only moves valued -30000: 10
beyond BookMoves: 0
not found by the engine lookup: 0
unparsable sfen: 0
note: 1000 positions are written with ply 0; BookMoves=200 still limits the game ply, so the book is not used after move 200
ply 0 with IgnoreBookPly=false (never found in a game): 0 ()
own book suppressed by the book options (book moves exist, none chosen): 0 ()
own book may repeat a previous position (chosen move value <= draw value): 0 ()
info: valued book suppressed by the book options: 0 ()
info: valued book move chosen even when it repeats (value <= draw value): 0 ()
result: OK
```

| 行 | 意味 |
|---|---|
| `positions` | 定跡ファイルに直接載っている局面 (重複を除く) |
| `flipped lookups` | 反転して引く局面 (`FlippedBook=true` のとき) |
| `fired` | 定跡の手が選ばれる局面 |
| `no legal book moves` | 合法な定跡手が無い局面 (`none` だけ等) |
| `only moves valued -30000` | 合法な手が全部値 −30000 の局面。書き出しは bench・record をこの値で出し、`BookEval*Limit` を −30000 まで下げない限り選ばれないので、問題に数えない |
| `beyond BookMoves` | 手数が `BookMoves` を超える局面。問題に数えない |
| `note: ... ply 0` | 手数 0 で書かれた局面の数 (定跡ファイルに直接載っている局面だけ)。手数を無視して引いても、`BookMoves` は対局の手数と比べるので、`BookMoves` より後の手では引かれない (既定の 16 では 17 手目から定跡を使わない) |
| `ply 0 with IgnoreBookPly=false` | 問題。手数 0 の局面を手数込みのキーで引こうとしている |
| `own book suppressed ...` | 問題。書き出しの定跡で発動しない局面。手番ごとの数と例 |
| `own book may repeat ...` | 問題。書き出しの定跡で、過去の局面へ戻っても選ばれる手 (手と値) と手番の千日手の値 |
| `info: valued book ...` | 値のある定跡の同じ項目。問題に数えない |

`.ybb` の定跡は局面を列挙できないので、引く順には入れますが検査する局面には入れません。

## 検査しないこと

- 千日手の項は、局面の履歴が無いときに選ばれる手だけを見ます。`BookSelectValue=true` では値の最大の手 1 つだけを選ぶので、その手が繰り返しで外れたときに選ばれる 2 番手は数えません。書き出しの定跡は main と alt が同じ値なので、外れた後の手も同じ値で外れ、この違いは値のある定跡でだけ起きます。
- 局面の履歴があると、外した繰り返しの手を千日手の値とみなして他の手と比べ直すので、評価値の差の条件で残りの手も外れることがあります。これも数えません。
- `BookExploreFile` の指定は見ません。

## 書き出しの定跡とオプションの関係

`book_mine master export` は main・alt を値 100・depth 0、bench・record を値 −30000 で書き出します。そのため、手番の `BookEval*Limit` が 101 以上だとその手番の書き出しの定跡は全部発動せず、`BookDepthLimit` (先後別も) が 1 以上だと全部発動せず、手番の `DrawValue*` が 100 以上だと過去の局面へ戻る main・alt を外さなくなります。設定を変えたら、配備の前に検査をし直します。
