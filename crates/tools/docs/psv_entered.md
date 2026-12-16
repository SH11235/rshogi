# psv_entered — 入玉局面の抽出と教師の評価値の差し替え

どちらかの玉が敵陣三段に入った行を PSV から抜き出します。別のモデルで評価し直した値を、元の行順を保って単一ラベルまたは [dual-label PSV](psv_dual_label.md) に戻せます。

## クイックスタート

```bash
cargo run -p tools --release --bin psv_entered -- extract \
  --input material.psv \
  --out material.entered.psv
```

入玉の行を 40 byte のまま入力順に書き出します。終わると `records=` (入力の行数) と `entered=` (書いた行数) を表示します。

[rescore_psv](rescore_psv.md) などで採点し直すときは、戻し方に合わせて出力を選びます。

| 目的 | コマンド | 用意するもの |
|---|---|---|
| 単一ラベルで探索木の印も残す | [merge-score](#merge-score) | score だけを書き換えた PSV |
| 2 種類のラベルを持たせる | [merge-dual](#merge-dual) | 採点し直した PSV と、必要なら DL の評価値 |
| 既存の 2 種類のうち base score だけを変える | [relabel-dual](#relabel-dual) | 抽出したままの PSV と別ファイルの評価値 |

## extract

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input PATH` | 必須 | 元の PSV（1 行 40 byte） |
| `--out PATH` | 必須 | 入玉の行だけの PSV |

入玉の判定は [`psv_gate_by_king_zone`](psv_gate_by_king_zone.md) の `--tiers entered` と同じ
(先手玉が一〜三段目、または後手玉が七〜九段目) です。packed sfen の先頭にある両玉のマスだけを読み、
局面を組み立てないので、数百億行でも読み書きの速さで処理できます。盤面の残りは検査しません
(玉のマスが 81 以上か、両玉が同じマスのときだけ失敗します)。

## merge-dual

| オプション | デフォルト | 説明 |
|---|---|---|
| `--base PATH` | 必須 | 元の空でない PSV |
| `--sparse PATH` | 必須 | 抽出順に採点し直した PSV（1 ファイル） |
| `--dl-scores PATH` | — | 全行の DL score（i16 LE）。省略時は元の score |
| `--out PATH` | 必須 | dual-label PSV の出力先 |
| `--out-mask PATH` | — | 入玉を示すビットマップの出力先 |

```bash
cargo run -p tools --release --bin psv_entered -- merge-dual \
  --base material.psv \
  --sparse relabeled/material.entered.psv \
  --out material.dual.psv
```

元の PSV を 1 回読み、行ごとに次を書きます。

| offset | 中身 |
|---|---|
| 0-31, 36-38 | 元の行のまま |
| 32-33 (base score) | 入玉の行は `--sparse` の次の 1 行の score、それ以外は元の score |
| 34-35 (DL score) | `--dl-scores` の値。省略したときは元の行の score |
| 39 | 入玉の行は 1、それ以外は 0 |

元の PSV が空 (0 行) なら失敗します。終わると `records=`・`entered=` と、上書きした元の move16・padding が 0 でなかった行数
(`overwritten_nonzero_move16=`・`overwritten_nonzero_padding=`) を表示します。元の PSV に dual-label PSV を渡して
`--dl-scores` を省くと offset 34 の DL score が元の score で上書きされるので、この数で気付けます。

`psv_dual_label embed` に「入玉の行の score を差し替えた PSV」「DL score の sidecar」「入玉の bitmap」を渡したときと同じバイト列になります。

- `--sparse` は `extract` の出力を付け直したもので、行順はそのままにします。sfen・move16・gamePly・game_result（score と padding を除く）が
  元の入玉の行と順に一致しなければ中断し、行数が元の入玉の行数と合わなければ失敗します。
  付け直しには score だけを書き換えるモード (`rescore_psv` の ONNX・内蔵 NNUE での score の付け直しなど) を使います。
  move16 を最善手に書き換える・局面を葉に置き換えるモードで付け直した行は、一致しないので受け付けません。
- `--dl-scores` は i16 LE × 行数の sidecar で、サイズが合わなければ失敗します。元の score が既に DL の値なら省略します。
- `--out-mask` は入玉の行の LSB-first bitmap (`psv_dual_label` の `entered.bits` と同じ形) です。
- 出力は `<out>.partial` に書き、書き終えてから `--out-mask`（指定時）、`--out` の順に名前を変えて公開します。
  本体の名前変更が完了する前に失敗すると、新しい本体は公開されず、マスクだけが公開されている場合があります。
  Unix では両方の公開後に親ディレクトリの同期に失敗しても非ゼロで終了します。失敗時に削除するのは `.partial` だけです。
  出力が入力と同じ実体を指すとき、出力どうしが同じ実体を指すときは、書く前に拒否します。

## relabel-dual

| オプション | デフォルト | 説明 |
|---|---|---|
| `--base PATH` | 必須 | 元の dual-label PSV |
| `--sparse PATH` | 必須 | 抽出したままの PSV（1 個以上、元の順に繰り返す） |
| `--scores PATH` | 必須 | 各 `--sparse` に対応する i16 LE の評価値（同数、同順） |
| `--out PATH` | 必須 | 差し替えた dual-label PSV の出力先 |

`merge-dual` で作った dual-label PSV を 1 回読み、入玉の行の base score だけを差し替えます。
同じ PSV から `extract` で抜き出した行を順序を保って分割し、
各 part を [`rescore_psv --out-scores`](rescore_psv.md) で採点します。

```bash
cargo run -p tools --release --bin psv_entered -- relabel-dual \
  --base material.dual.psv \
  --sparse part0.psv --sparse part1.psv \
  --scores part0.psv.scores.i16 --scores part1.psv.scores.i16 \
  --out material.relabeled.dual.psv
```

| offset | 中身 |
|---|---|
| 0-31, 36-38 | 元の行のまま |
| 32-33 (base score) | 入玉の行は対応する `--scores` の i16 LE、それ以外は元の score |
| 34-35 (DL score) | 元の行のまま |
| 39 | 元の行のまま (入玉の行は 1、それ以外は 0) |

- `--sparse` と `--scores` は同じ個数を 1 個以上指定します。それぞれの指定順で対応付け、part を順につなげて読みます。
- 書き始める前に、各 PSV のサイズが 40 byte の倍数で、各 sidecar のサイズが対応する PSV の行数 × 2 byte であることを確かめます。
- 元の全行で offset 39 が入玉判定と一致することを確かめます。入玉の行は、対応する `--sparse` の行と全 40 byte が一致している必要があります。
  どちらかが一致しないときは行番号 (0 始まり) を示して中断します。入玉の行が `--sparse` に足りないときや、余るときも失敗します。
- 出力とその `<out>.partial` がどの入力とも同じ実体を指さないことを確かめます。すべて書けてから出力を公開し、書く途中で失敗したときは `.partial` を消します。

入力の行順はそのままです。終わると `records=` (入力の行数)、`entered=` (入玉の行数)、
`changed=` (base score が実際に変わった行数) を表示します。

## merge-score

| オプション | デフォルト | 説明 |
|---|---|---|
| `--base PATH` | 必須 | 元の空でない単一ラベル PSV |
| `--sparse PATH` | 必須 | score だけを付け直した PSV（1 個以上、元の順に繰り返す） |
| `--out PATH` | 必須 | 差し替えた単一ラベル PSV の出力先 |

同じ base から `extract` で抜き出した入玉の行を、行順を保って score だけ付け直し、単一ラベルのまま戻します。
探索木の局面を示す byte 39 の bit 1 も保持するので、[`gensfen` の探索木内の局面の採取](gensfen.md#探索木内の局面の採取)で `--tree-sample-p` と `--tree-sample-out` を併用して生成した PSV にも使えます。

```bash
cargo run -p tools --release --bin psv_entered -- merge-score \
  --base material.psv \
  --sparse relabeled/part0.psv --sparse relabeled/part1.psv \
  --out material.relabeled.psv
```

| offset | 中身 |
|---|---|
| 0-31, 34-38 | 元の行のまま (move16・gamePly・game_result も保持) |
| 32-33 (score) | 入玉の行は `--sparse` の次の行の score、それ以外は元の score |
| 39 (padding) | 全 bit を元の行のまま保持 |

- `--sparse` は 1 個以上指定し、指定順につなげて読みます。分割しない場合も使えます。
- 書き始める前に、すべての入力のサイズが 40 byte の倍数であることを確かめます。base が空 (0 行) なら失敗します。
- 入玉の行と対応する sparse の行は、offset 32-33 以外の 38 byte がすべて一致する必要があります。
  padding も比較するため、score 以外を書き換える付け直し方は受け付けません。
- 不一致・sparse の不足・余りでは、0 始まりの行番号を示して中断します。余りの行番号は sparse 全体を通した番号です。
- 出力と `<out>.partial` が入力と同じ実体を指す場合は書く前に拒否します。
  `<out>.partial` に書き、全検査の成功後に rename で公開します。途中で失敗したときは partial を消します。

入力順を保ち、buffered read/write で処理します。ピークメモリは入力行数に依存しません。
終わると `records=` (base の行数)、`entered=` (入玉の行数)、`changed=` (score が実際に変わった行数)、
`tree_marked=` (出力全体で byte 39 の bit 1 が立っている行数) を表示します。
