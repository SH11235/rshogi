# book_option_check

`book_option_check` は、対局で使う定跡とエンジンの定跡オプションの組み合わせを配備の前に検査するツールです。定跡の全局面を、エンジンの probe と同じ絞り込み (合法性・`BookDepthLimit`・評価値の下限と差・`BookSelectValue`・`NarrowBook`・`ConsiderBookMoveCount`) で引き、次の 2 つを数えて局面の例を出します。

- **発動しない局面**: 定跡に合法な手があるのに、設定のせいで 1 手も選ばれない局面。値が全部 `BookEval*Limit` より低い、筆頭手の depth が `BookDepthLimit` に届かない、など。
- **過去の局面へ戻る手を選びうる局面**: probe は、指すと直近の局面へ戻る定跡手のうち値が千日手の値 (`DrawValueBlack` / `DrawValueWhite`) より良い手を外します。値が千日手の値以下の手は外さないので、局面が戻っても同じ手を指して千日手へ向かいます。千日手になるかは対局の手順で決まるので、選ばれうる手の値と手番の千日手の値の比較で数えます。

`IgnoreBookPly=false` のときに手数 0 で書かれた局面 (対局の局面の手数は 1 から数えるので引けない) も問題として数えます。問題が 1 つでもあれば終了コード 1、無ければ 0、入力の誤りは 2 です。

## 使い方

```bash
cargo run -p tools --release --bin book_option_check -- \
  --book book/book.db \
  --csa-config denryu.toml \
  --option DrawValueBlack=-70 --option DrawValueWhite=70
```

| オプション | 既定値 | 説明 |
|---|---:|---|
| `--book <PATH>` | 必須 | エンジンの `BookDir` と `BookFile` を合わせたパス。優先定跡 (`<名前>-000.db` 等) もエンジンと同じ順に読み、同じ順で引く |
| `--csa-config <PATH>` | なし | csa_client の設定ファイル。`[engine.options]` を USI のオプションとして読む |
| `--option <NAME=VALUE>` | なし | USI のオプション。`--csa-config` の後に当てる (複数可) |
| `--examples <N>` | 5 | 問題ごとに出す局面の例の数 |

設定はエンジンの起動時の既定値から始め、`--csa-config`、`--option` の順に当てます。読むオプションは `USI_OwnBook`・`IgnoreBookPly`・`FlippedBook`・`BookMoves`・`BookEvalDiff`・`BookEvalBlackDiff`・`BookEvalWhiteDiff`・`BookEvalBlackLimit`・`BookEvalWhiteLimit`・`BookDepthLimit`・`BookDepthBlackLimit`・`BookDepthWhiteLimit`・`BookSelectValue`・`BookValueTieBreak`・`NarrowBook`・`ConsiderBookMoveCount`・`DrawValueBlack`・`DrawValueWhite` で、解釈はエンジンの `setoption` と同じです。値が読めないオプションはエラーにします。それ以外の名前は無視します。`USI_OwnBook=false` なら定跡を使わない設定として問題にします。

## 出力

```text
settings: USI_OwnBook=true IgnoreBookPly=true FlippedBook=false BookMoves=200 ...
book: book/book.db
positions: 780036
fired: 774444
no legal book moves: 0
only moves valued -30000: 5592
beyond BookMoves: 0
not found by the engine lookup: 0
unparsable sfen: 0
ply 0 with IgnoreBookPly=false (never found in a game): 0 ()
suppressed by the book options (book moves exist, none chosen): 0 ()
may repeat a previous position (chosen move value <= draw value): 0 ()
result: OK
```

| 行 | 意味 |
|---|---|
| `fired` | 定跡の手が選ばれる局面 |
| `no legal book moves` | 合法な定跡手が無い局面 (`none` だけ等) |
| `only moves valued -30000` | 合法な手が全部値 −30000 の局面。`book_mine master export` は bench・record をこの値で書き出し、`BookEval*Limit` を −30000 まで下げない限り選ばれないので、問題に数えない |
| `beyond BookMoves` | 手数が `BookMoves` を超える局面 (手数 0 の局面は手数が分からないので数えない)。問題に数えない |
| `ply 0 with IgnoreBookPly=false` | 問題。手数 0 の局面を手数込みのキーで引こうとしている |
| `suppressed by the book options` | 問題。発動しない局面。手番ごとの数と例 |
| `may repeat a previous position` | 問題。過去の局面へ戻っても選ばれる手 (手と値) と手番の千日手の値 |

`.ybb` の定跡は局面を列挙できないので、引く順には入れますが検査する局面には入れません。

## 自前の定跡の書き出しとの関係

`book_mine master export` は main・alt を値 100・depth 0、bench・record を値 −30000 で書き出します。そのため、手番の `BookEval*Limit` が 101 以上だとその手番の自前の定跡は全部発動せず、`BookDepthLimit` (先後別も) が 1 以上だと全部発動せず、手番の `DrawValue*` が 100 以上だと過去の局面へ戻る main・alt を外さなくなります。設定を変えたら、配備の前に検査をし直します。
