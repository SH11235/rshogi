# book_option_check — 対局の設定で定跡手が選ばれるかを調べる

対局に使う定跡を一括で読み込み、指定した手の選択条件で全局面を調べます。合法な定跡手があるのに 1 手も選ばれない局面と、過去の局面に戻る手を選びうる局面の数と例を表示します。定跡やオプションを変えたら、配備の前に実行してください。

## クイックスタート

```bash
cargo run -p tools --release --bin book_option_check -- \
  --book book/book.db \
  --own-book book/book-000.db \
  --csa-config csa_client.toml \
  --option DrawValueBlack=-50 --option DrawValueWhite=50
```

- `book_mine master export` で書き出した定跡をすべて `--own-book` で指定します。手ごとに評価値を持つ定跡だけを使うときは `--no-own-book` を指定します。両方の指定も両方の省略も入力エラーです。
- エンジンの隣の `engine_options.txt` は読みません。そこで固定した値は `--option` で渡してください。

## オプション

| オプション | デフォルト | 説明 |
|---|---:|---|
| `--book PATH` | 必須 | エンジンの `BookDir` と `BookFile` を合わせたパス。優先定跡 (`<名前>-000.db` 等) もエンジンと同じ順に読み、同じ順で引く |
| `--own-book PATH` | — | `--no-own-book` が無ければ必須。 引く順の定跡のうち、`book_mine master export` の書き出し (複数可)。定跡が有効なときに引く順に無いパスを指定するとエラー。指定しない定跡は値のある定跡として扱う |
| `--no-own-book` | off | 書き出しの定跡を使わず、値のある定跡だけを検査する。`--own-book` とは併用できない |
| `--csa-config PATH` | — | csa_client の設定ファイル。`[engine.options]` を csa_client がエンジンへ送るのと同じ文字列 (`200.0` は `200`) で読む |
| `--option NAME=VALUE` | — | USI のオプション。`--csa-config` の後に当てる (複数可) |
| `--examples N` | `5` | 項目ごとに出す局面の例の数 |

## 対局の設定を再現する

設定はエンジンの起動時の既定値から始め、`--csa-config`、`--option` の順に適用します。次の名前だけを扱います。TOML の設定値は整数・浮動小数点数・真偽値・文字列を読み取り、配列・テーブル・日時は無視します。

- 定跡の使用と局面の照合には `USI_OwnBook`・`IgnoreBookPly`・`FlippedBook`・`BookMoves` を使います。
- 合法手を絞るときは `BookEvalDiff`・`BookEvalBlackDiff`・`BookEvalWhiteDiff`・`BookEvalBlackLimit`・`BookEvalWhiteLimit`・`BookDepthLimit`・`BookDepthBlackLimit`・`BookDepthWhiteLimit` を使います。
- 手の選択と繰り返しの判定には `BookSelectValue`・`BookValueTieBreak`・`NarrowBook`・`ConsiderBookMoveCount`・`DrawValueBlack`・`DrawValueWhite` を使います。

真偽値は `IgnoreBookPly` を含め、`true` と `1` だけを真とし、それ以外は偽とします。整数の設定値を符号付き 32 ビット整数に変換できない場合や、`BookValueTieBreak` が `count`・`depth`・`random` 以外の場合はエラーになります。先後別の評価値差と深さは −1〜99999 の範囲外ならエラーになり、`DrawValueBlack`・`DrawValueWhite` は −30000〜30000 に収めます。

先後別の評価値差（`BookEvalBlackDiff`・`BookEvalWhiteDiff`）に `-1` を指定すると `BookEvalDiff` を、深さの下限（`BookDepthBlackLimit`・`BookDepthWhiteLimit`）に `-1` を指定すると `BookDepthLimit` を使います。この 4 項目に `0` を指定すると、そのまま 0 を使います。

エンジンが引くキーが同じ局面は、複数の定跡や複数の行にあっても 1 回だけ数えます。判定には、検索順で最初にその局面の指し手行が見つかった定跡の役割を使います。テキスト定跡では、`sfen` 行だけの局面は検索に当たりませんが、`none` の行も指し手行に含めます。

`FlippedBook=true` なら、各局面を反転した局面もエンジンが反転して引くときに数え、反転した局面の手番の下限と千日手の値で判定します。

`.ybb` の定跡は局面を列挙できないので、引く順には入れますが検査する局面には入れません。

## 出力の読み方

終了コードは問題が無ければ 0、問題が 1 つでもあれば 1、入力の誤りは 2 です。`USI_OwnBook=false` または `BookMoves < 1` なら、定跡に手数 0 の局面があっても実戦の初手から定跡を使えません。この場合は `--own-book` のパスの照合も定跡ファイルの読み込みも行わず、終了コード 1 で終わります。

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
| `positions` | 定跡の `sfen` 行を読んで初めて数えた局面。先に反転検索で数えた局面は、後の定跡に直接載っていても含めない |
| `flipped lookups` | 反転検索で初めて数えた局面 (`FlippedBook=true` のとき) |
| `fired` | 定跡の手が選ばれる局面 |
| `no legal book moves` | 合法な定跡手が無い局面 (`none` だけ等) |
| `only moves valued -30000` | 1 手も選ばれず、合法手の最高値が −30000 以下の局面。問題に数えない |
| `beyond BookMoves` | 手数が `BookMoves` を超える局面。問題に数えない |
| `not found by the engine lookup` | エンジンと同じ引き方で見つからなかった局面 |
| `unparsable sfen` | SFEN を読み取れなかった局面 |
| `note: ... ply 0` | `IgnoreBookPly=true` のとき、`positions` に数えた局面のうち手数 0 のものの数。手数を無視して引いても、`BookMoves` は対局の手数と比べるので、`BookMoves` より後の手では引かれない (既定の 16 では 17 手目から定跡を使わない) |
| `ply 0 with IgnoreBookPly=false` | 問題。手数 0 の局面を手数込みのキーで引こうとしている |
| `own book suppressed ...` | 問題。書き出しの定跡で発動しない局面。手番ごとの数と例 |
| `own book may repeat ...` | 問題。書き出しの定跡で、千日手の値以下の選択候補 (手と値) と手番の千日手の値 |
| `info: valued book ...` | 値のある定跡の同じ項目。問題に数えない |

## 問題が見つかったとき

- 手数 0 の局面はどの定跡でも `IgnoreBookPly=false` だと問題になります。対局の手数は 1 から始まるためです。
- 発動しない局面と繰り返しの可能性は、実際に引いた定跡が `--own-book` のときだけ問題に数えます。値のある定跡では意図した選択のことがあるため、`info:` に項目ごとの手番別件数と最大 `--examples` 件の局面例を示し、終了コードには反映しません。
- エンジンは直近 16 手以内の局面に戻る手について、通常の千日手なら手の値が千日手の値を上回る場合にだけ候補から外します。連続王手の千日手なら、手の値にかかわらず、自分が王手を続ける手は外し、相手が王手を続ける手は残します。
- このツールは対局履歴を使わず、千日手の値以下の候補がある局面を「繰り返しの可能性あり」として数えます。実際に局面が戻るか、連続王手になるかは判定しません。

### 書き出した定跡で確かめる値

`book_mine master export` は main・alt を値 100、深さ 0 で書き出します。bench・record の値は −30000 です。通常の定跡選択では、評価値の下限を −30000 まで下げない限り bench・record は選ばれません。

次の表は通常の定跡選択に適用されます。繰り返しの判定後に残った合法な定跡手と `BookExploreFile` の候補に共通の手があれば、エンジンは深さや評価値の制限を適用せず、共通の手から等確率で選びます。bench・record も選ばれることがあります。このツールはこの乱択を検査しません。

| 設定 | 影響 |
|---|---|
| 手番の `BookEval*Limit` が 101 以上 | その手番の候補がすべて下限を下回る |
| `BookDepthLimit`（先後別も含む）が 1 以上 | 筆頭手の深さが足りず、その設定が効く局面では発動しない |
| 手番の `DrawValue*` が 100 以上 | 通常の千日手の場合、過去の局面へ戻る main・alt を外さない |

## 検査しないこと

- エンジンは読み込めなかった定跡ファイルを飛ばして残りを使います。このツールは優先定跡を含め、1 ファイルでも読み込みに失敗すると終了コード 2 で検査を中断します。
- このツールは `BookOnTheFly=true` の逐次読み込みを再現せず、テキスト定跡の `sfen` 行の並び順も検査しません。逐次読み込みでは、`IgnoreBookPly=false` でも手数を除いた SFEN のバイト順に並べる必要があります。
- 指し手行のない `sfen` 行を見つけると、逐次読み込みでは同じファイル内の反転局面を探しません。このツールでは `FlippedBook=true` なら反転局面を探すため、実戦と異なる手が候補になることがあります。
- 千日手の項は、局面の履歴が無いときに選ばれる手だけを見ます。`BookSelectValue=true` のとき、最高値の候補のうち `BookValueTieBreak=count`・`depth` では選ばれる 1 手だけを、`random` では全手を検査します。履歴によって候補が外れた後の再選択は検査しません。書き出した定跡で main と alt が同じ値でも、片方だけが自分の連続王手になる場合は、その手だけが外れることがあります。
- 局面の履歴があると、外した繰り返しの手を千日手の値とみなして他の手と比べ直すので、評価値の差の条件で残りの手も外れることがあります。これも数えません。
- `BookExploreFile` の指定は見ません。
