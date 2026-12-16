# floodgate_record — Floodgate の対局成績の集計

`csa_client` が 1 局ずつ保存した JSONL を読み、1 つのエンジンの先後別・相手別の成績、負けや引き分けの一覧、実戦での NPS を表示します。相手が毎局変わる連続対局に使えます。`tournament` で 2 つのエンジンを対戦させて Elo や SPRT を調べるときは [analyze_selfplay](analyze_selfplay.md) を使います。

## クイックスタート

```bash
cargo build --release -p tools --bin floodgate_record
./target/release/floodgate_record --config ~/floodgate/active.toml --fetch-ratings
```

- `csa_client` で JSONL の保存を有効にし、対局に使った TOML を渡します。読み込むディレクトリと対象エンジンなどを標準エラー出力に 1 行で表示します。
- レートが不要なら `--fetch-ratings` を外します。設定ファイルが無いときは `--dir ~/floodgate/records/jsonl --me YourEngineName` で集計できます。
- ビルドと実行をまとめるときは `cargo run --release -p tools --bin floodgate_record --` の後に引数を続けます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--config TOML` | — | `csa_client` の設定ファイル。省くと環境変数 `CSA_CLIENT_CONFIG` を使う（空なら未設定） |
| `--dir DIR` | — | 直下の `*.jsonl` を集計する。省くと設定の JSONL 出力先、設定が無ければ `.` |
| `--me NAME` | — | 集計するエンジン。省くと設定の `server.id`、それも無ければ最も多くの対局に登場する名前（同数なら辞書順で最後の名前） |
| `--watch NAMES` | — | 注目する相手（カンマ区切り、部分一致）。該当する対戦の一覧を追加する |
| `--fetch-ratings` | off | wdoor の現在のレートを取得し、自分と相手の名前に `(R<rate>)` を添える |
| `--ratings-cache FILE` | — | `--fetch-ratings` が必要。設定を使うときは `<record.dir>/ratings_cache.tsv` に保存する |
| `--ratings-max-age SEC` | `0` | `--fetch-ratings` が必要。キャッシュを再利用する秒数。0 は毎回取得する |
| `--ratings-history FILE` | — | `--fetch-ratings` が必要。自分のレートの履歴。設定を使うときは `<record.dir>/ratings_history.tsv` に保存する |

## 集計する対局を選ぶ

```bash
export CSA_CLIENT_CONFIG=~/floodgate/active.toml
./target/release/floodgate_record --fetch-ratings --watch Suisho,dlshogi,nshogi
```

コマンドラインの指定を設定より優先します。複数の名前で指したログが混ざるときは、設定か `--me` で名前を指定してください。次は設定のうち集計に使う部分です。

```toml
[server]
id = "YourEngineName"

[record]
dir = "/path/to/floodgate/records"
save_jsonl = true
# jsonl_out = "/path/to/elsewhere"
```

通常は `<record.dir>/jsonl/` を読み、`jsonl_out` があればそちらを読みます。キャッシュと履歴の既定の置き場はどちらも `record.dir` 直下です。TOML の相対パスは設定ファイルのあるディレクトリを基準にします。`csa_client` は実行時の作業ディレクトリを基準にするので、共用する設定には絶対パスをお勧めします。対局時に `--record-dir` などで上書きした値は引き継ぎません。

## レートを記録する

```bash
./target/release/floodgate_record --dir ~/floodgate/records/jsonl \
  --fetch-ratings --ratings-cache ratings.tsv --ratings-max-age 21600 \
  --ratings-history history.tsv
```

wdoor は対局時点のレートを提供していません。表示するのは日次更新の表の値です。取得にはネットワークが要ります。

- レートを 1 件以上取得すると `名前<TAB>レート` でキャッシュを保存します。取得に失敗した場合や 0 件だった場合は既存のキャッシュを上書きせずに使い、それも読めなければレートを付けずに集計を続けます。
- 上の例ではキャッシュの更新から 21600 秒（6 時間）以内で、キャッシュから 1 件以上読み取れれば通信を省きます。ただし履歴に当日（日本時間）の自分の記録が無ければ取得します。
- 取得した表に自分が載っていれば、履歴に `ページの日付<TAB>名前<TAB>レート` を追記します。同じ日付・名前では最初に観測した値を残します。一時ファイルで履歴全体を置き換えるため、同時に書くと一方の追記が消えます。同じ履歴を使う集計は 1 回ずつ実行してください。

## 結果の読み方

| 表示 | 内容 |
|---|---|
| 通算・先手番・後手番 | 勝ち・負け・引き分け（W-L-D）と勝率（勝数 ÷ 全局数と、引き分けを除いた勝率）。最上位では先手がほぼ勝つため、後手での勝ちにも注目する |
| 実戦 NPS | 対象エンジンの `eval.time_ms` が 500 以上の手での `eval.nps` の中央値 |
| 相手別成績 | 相手ごとの W-L-D |
| 後手勝ち | 相手名・終局理由・手数。`--watch` に該当する相手には `★上位AI` が付く |
| 負け・引き分け | それぞれ手番・相手名・終局理由・手数 |
| 注目相手との対戦 | `--watch` を指定したときだけ表示する |

先後別で全局引き分けなら「引分除」は `-`、通算で決着局が無ければ `0%` です。実戦 NPS は百万単位（`M`）と対象の手の数（`n`）を表示します。

### 対局者と勝敗の判定

1 局 1 ファイルの `meta`・`move`・`result` 行を読みます。両者の `move.engine` のうち `ply` が 1 の名前が先手、もう一方が後手です。後手が 1 手も指さず負けたときはファイル名の `..._vs_{gote}` から補います。

`move.engine` と `result.winner` には CSA の名前がそのまま入り、ファイル名と `meta` のラベルには記号を置き換えた名前が入ります。集計・`--me`・`--watch`・レート表・キャッシュの照合では、日本語を含む Unicode の文字・数字と `-`・`_` を残し、それ以外を `_` に置き換えます。空の名前は `unknown` に置き換えます。ただし、`result.winner` が空文字列の場合は勝者なしとして扱います。レートは置き換え後の名前が完全に一致するときだけ表示します。

- 空行と JSON として読めない行は無視します。`result` 行の無い進行中の対局と、初手の名前を特定できない局は除外件数にも入れずに読み飛ばします。`interrupted`・`censored` と、旧形式の CSA ログで `draw` の理由がこのどちらかの局は未決として除きます。
- それ以外は `result.winner` が自分なら勝ち、別の名前なら負けです。勝者が無いときは `reason` が `sennichite`・`max_moves`・`jishogi` の局だけ引き分けです。手数は `plies` を使います。
- 理由不明の `draw` や勝者の無い `resign`・`win_declaration` は、サーバーから結果を受信できなかった旧ログと区別できないので除きます。`source: "csa_client"` だけでは新旧を判別できません。旧形式の `max_moves` は打ち切りと引き分けを区別できないため引き分けに数えます。

## うまくいかないとき

| 症状 | 対処 |
|---|---|
| 設定から集計先を決められない | `record.enabled` と `record.save_jsonl` を確認する。無効なら既存のログを `--dir` で指定する |
| 完了局が見つからない | 指定先の直下に初手（`ply == 1`）の `engine` と `result` 行を含む JSONL があるか確かめる |
| 集計が 0 局になる | 冒頭の対象外・未決の除外件数と `--me` を確認する。`result` 行と初手の `engine` がある局が 1 局以上あれば全局未決でも 0 局と表示する |

## 関連資料

- [Floodgate 用の設定例](../../../docs/examples/csa-client-floodgate.toml.example)
- [csa_client の設定と終局理由](../../../docs/csa-client.md#終局理由の記録)
- [kifu_player でレートを表示する](kifu_player.md)
