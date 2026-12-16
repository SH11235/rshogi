# relabel_psv — PSV の評価値を勝敗で付け直す

PackedSfenValue（PSV）の各行で、手番側の勝敗 `game_result` に応じて `score` を勝ちなら正、負けなら負、引き分けなら 0 にします。宣言勝ちできる局面を勝ち扱いにしたり、[gensfen](gensfen.md) で手を乱択した記録（diversion）を使って、その影響を受けた可能性のある行を除いたりできます。

## クイックスタート

```bash
cargo run -p tools --release --bin relabel_psv -- \
  --input "$SHOGI_DATA/teachers/input-*.psv" \
  --output "$SHOGI_DATA/teachers/relabelled.psv"
```

既定の `--win-cp 2500` では次のように書き換えます。

| `game_result` | 新しい `score` |
|---:|---:|
| `1` | `+2500` |
| `0` | `0` |
| `-1` | `-2500` |

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | 入力 PSV。複数指定・カンマ区切り・glob に対応し、展開後は辞書順に読む |
| `--output PATH` | — | 出力 PSV。`--dry-run` を省くと必須 |
| `--win-cp N` | `2500` | 勝敗に割り当てる絶対値（1〜31999）。score-drop の番兵値 32000 を避ける |
| `--declaration-override` | off | 27 点法で宣言勝ちできる局面を勝ち扱いにする |
| `--deblunder` | off | 乱択の影響を受け得る行を除く。`--game-id-sidecar` と `--diversions` が必要 |
| `--game-id-sidecar PATH` | — | 入力と 1 対 1・同順の対局 ID（u32、リトルエンディアン）。`--deblunder` が必要 |
| `--diversions PATH` | — | gensfen の result JSONL。カンマ区切り・glob に対応。`--deblunder` が必要 |
| `--deblunder-mode MODE` | — | 除外の方式（下表）。`--deblunder` が必要。省略時は `drop-before-last` |
| `--flip-threshold N` | `300` | 元の score の符号を使う絶対値の下限（0〜10000 cp）。`drop-contaminated` で使う |
| `--gap-threshold N` | `100` | 評価値の差で除外する下限（0〜10000 cp）。`drop-contaminated` で使う |
| `--dry-run` | off | PSV を作らず同じ判定と集計を行う。`--output` は無視する |
| `--emit-verdict-sidecar PATH` | — | 全入力行の判定を保存する。`--dry-run` と併用可 |

## 宣言勝ちできる局面を勝ち扱いにする

`--declaration-override` を付けると各 PackedSfen を復号し、手番側が 27 点法で宣言勝ちできる局面の `score` を対局結果にかかわらず `+win-cp` にします。局面を構築する分だけ処理が増えます。

## 乱択の記録を使って行を除く

`gensfen --emit-game-id-sidecar` で対局 ID を保存し、JSONL は既定の全量記録にしてください。`gensfen --omit-diversions` で作ったログは `diversions` が無いためエラーになります。

まず `--dry-run` で除外率と評価値の差の分布を調べます。条件を決めたら同じ入力で PSV を書きます。`drop-contaminated` はシャッフル前に使ってください。

```bash
cargo build -p tools --release --bin relabel_psv
dir="$SHOGI_DATA/teachers"
args=(
  --input "$dir/gensfen.psv" --deblunder --deblunder-mode drop-contaminated
  --game-id-sidecar "$dir/gensfen.game_ids.bin" --diversions "$dir/gensfen.jsonl"
)
./target/release/relabel_psv "${args[@]}" --dry-run
./target/release/relabel_psv "${args[@]}" --flip-threshold 300 --gap-threshold 100 \
  --output "$dir/gensfen-relabelled.psv"
```

result JSONL の `ply` は開始局面からの相対手数です。`start_sfen` の開始手数を使い、`start_ply + ply - 1` で PSV の絶対手数 `game_ply` に直します。どの方式も境界の行そのものを除きます。

| モード | 除外条件 | 既定 |
|---|---|---|
| `drop-before-last` | 最後の diversion 以前を除外する | 既定 |
| `drop-before-any` | 最初の diversion 以前を除外する | — |
| `drop-contaminated` | 汚染と判定した diversion のうち最大 ply 以前を除外する | — |

`--deblunder-mode` だけを指定すると処理前にエラーになります。`drop-before-last` と `drop-before-any` では、JSONL に無い対局 ID の行も残します。

### drop-contaminated の判定

乱択した手の行にある置換前の `score` を `e`、同じ行の `game_result` を `r`、JSONL の `score_gap_cp` を ±10000 に収めた値を `g` とします。表の「差で判定」は `g >= gap-threshold` なら汚染、それ以外なら温存です。

| 条件 | 判定 |
|---|---|
| `kind=random` | 汚染 |
| `r=±1`, `abs(e) >= flip-threshold`, `sign(e) == sign(r)` | 温存 |
| `r=±1`, `abs(e) >= flip-threshold`, `sign(e) != sign(r)` | flip 汚染 |
| `r=±1`, `abs(e) < flip-threshold` | `g < gap-threshold` なら温存、それ以外は gap 汚染 |
| `r=0` | `e` を使わず 差で判定 |
| diversion ply の PSV レコードが欠落 | 差で判定。欠落だけを理由に汚染とはしない |

乱択ごとに判定し、汚染と判定した最大の絶対手数までを除きます。汚染が無ければ全行を残します。同じ境界に理由が複数あるときは `random > missing_record > flip > gap` の順に理由を選びます。`kind` の無い記録は `multipv` として読みます。`multipv` で判定に必要な `score_gap_cp` が無いとエラーで止まります。

### 判定の限界

- 乱択が結果を変えなかったことを証明するものではありません。勝敗とラベルの整合性を調べるための判定です。
- 形勢差が大きい局面ほど符号が役立ちます。`abs(e) < flip-threshold` の互角の局面は差だけで判定します。
- `score_gap_cp` は上限を適用する前の差、`e` は PSV の ±10000 に収めた値です。元の尺度が違います。
- 生成時の `--random-multi-pv-diff` が `gap-threshold` 未満なら差による除外は起こりません。既定の 300 cp と 100 cp は仮の値です。本番データの一部で分布と閾値ごとの温存率を確かめてください。

## 判定ファイルの読み方

`--emit-verdict-sidecar` は残した行も含め、入力と同じ順に 1 行 1 バイト（u8）で書きます。

| 値 | 名前 | 意味 |
|---:|---|---|
| 0 | `kept` | 温存。diversion がない対局や汚染境界より後ろも含む |
| 1 | `dropped_flip` | 最大汚染境界の理由が score と result の符号不一致 |
| 2 | `dropped_gap` | 最大汚染境界の理由が gap 判定 |
| 3 | `dropped_missing_record` | diversion レコード欠落後の gap 判定 |
| 4 | `dropped_random` | 最大汚染境界の理由が `kind=random` |
| 5 | `dropped_legacy` | `drop-before-last` / `drop-before-any` による除外 |

## 統計 JSON

完了時に標準エラー出力へ JSON を 1 行出します。勝敗の件数は除外する行も含みます。対局別の集計、`decisions`、`gap_histogram` は `drop-contaminated` で調べます。

| フィールド | 内容 |
|---|---|
| `input_positions` | 入力局面数 |
| `wins` / `losses` / `draws` | game_result 別の relabel 件数 |
| `declaration_overrides` | 宣言勝ち override 件数 |
| `declaration_overrides_dropped` | override 対象かつ deblunder で除外された件数 |
| `deblunder_dropped_positions` | 除外局面数 |
| `diversion_games` | 入力 PSV に現れ、diversion を持つ対局数 |
| `contaminated_games` / `preserved_games` | 汚染あり / 汚染なしと判定した diversion 対局数 |
| `decisions.flip_contaminated` | flip 汚染 diversion 数 |
| `decisions.gap_contaminated` | レコードが存在する gap 汚染 diversion 数 |
| `decisions.missing_record_contaminated` | 欠落フォールバック後の汚染 diversion 数 |
| `decisions.missing_record_preserved` | 欠落フォールバック後の温存 diversion 数 |
| `decisions.random_contaminated` | random 汚染 diversion 数 |
| `draw_games_by_reason.max_moves` / `sennichite` / `other` | 対局ごとに先頭行が `r=0` なら result の `reason` 別に数える |

`gap_histogram` には、入力 PSV に現れた対局だけを使います。`score_gap_cp` を持つ全 MultiPV と、数値が記録された random の差を ±10000 に収めて数えます。

`boundaries_cp` は固定で `[0,50,100,200,300,500,1000,3000]`、`counts` は 9 要素で、順に
`g < 0`, `[0,50)`, `[50,100)`, `[100,200)`, `[200,300)`, `[300,500)`, `[500,1000)`,
`[1000,3000)`, `g >= 3000` を表します。`score_gap_cp=null` の random diversion は histogram に含めません。
`kind=random` は生成側で乱択前の保存局面を消去するため、汚染境界以前の PSV レコードが存在しない
ことがあります。この場合、`contaminated_games > 0` でも `deblunder_dropped_positions == 0` になり得ます。

## 入力順とメモリ

40 バイトの行を順に読み書きし、同じ入力とオプションなら出力はバイト単位で一致します。対局 ID も行ごとに読み、件数の不一致や末尾の半端なレコードはエラーにします。

- `drop-before-last` と `drop-before-any` は 1 行ずつ処理します。
- `drop-contaminated` は ID が変わるまで 1 対局分を保持し、判定して出力します。処理済みの ID が再び出る場合や、PSV の ID が JSONL に無い場合はエラーです。
- このときのピークメモリは 1 対局分の PSV と対局ごとの情報（連続性の記録を含む）で決まります。対局情報の基礎部分は 1 局約 47 バイトで、10 億局面が約 1,000 万局なら約 470 MB です。乱択の記録とメモリ管理領域が別に要ります。PSV の総行数自体には依存しません。

## 出力先の保護

実際に書く PSV と判定ファイルが互いに、または入力 PSV・対局 ID・result JSONL と同じ実体を指すと、上書き前に拒否します。相対パスの別表記、シンボリックリンク、Unix のハードリンクも調べます。`--dry-run` では使わない `--output` の衝突は検査しません。
