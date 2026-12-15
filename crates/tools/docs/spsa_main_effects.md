# spsa_main_effects

`spsa --dispatch async` の run-dir の記録から、摂動した各 param の勝敗への主効果を最小二乗で求めます。
学習率 0 (`r_end=0`) で摂動だけを掛けた run と組み合わせると、多数の有効/無効・係数の効果を 1 回の対局で
まとめて測れます (手順は [spsa の「摂動だけを掛けて主効果を測る」](spsa.md#摂動だけを掛けて主効果を測る))。

```bash
spsa_main_effects --run-dir runs/spsa/measure-20261216
```

## 読むもの

- `journal.jsonl`: 結果の届いた (`received` のある) pair だけを数え、その attempt の `dispatch` の `plus` / `minus` を、spsa が engine へ送るときと同じ丸め (int・bool は整数、それ以外は小数 6 桁) にしてから使います。
  θ への適用 (`accept`) の有無は見ません。対応する `dispatch` が無い、または attempt の食い違う `received` は数えず、
  `skipped_received` に件数を出します (spsa が書いた journal では通常 0)。
  改行で終わらない最終行は書き込み途中の断片として読み飛ばし、それ以外の壊れた行はエラーにします。
- `snapshots/snapshot-000000.json`: active な param の名前と順序。active な param に `r_end` が 0 でないものがあれば警告します
  (θ が動く run では、効果に更新の分が混ざります)。

batch の run (`journal.jsonl` が無い) は読みません。batch の中の pair は同じ向きの摂動なので、独立な摂動は batch の数しかありません。

## 当てはめ

pair ごとに、目的変数を 2 局の plus 視点の得点の和 (勝ち +1・引き分け 0・負け -1、-2〜2)、説明変数を param ごとの
`plus − minus` (bool なら ±1) とし、切片つきで最小二乗に当てます。丸めと clamp で plus と minus が同じになった
pair はその param の差が 0 として入ります。差が一度も付かなかった param は推定から外し、`-` と表示します。
pair の 2 局は先後を入れ替えた組なので、1 pair を 1 件として数えます。

## 出力

標準出力に、結果の届いた pair 数 (`received_pairs`)、残差の自由度、切片と、param ごとの次の列を出します。

| 列 | 意味 |
|---|---|
| `varied_pairs` | plus と minus の差が 0 でなかった pair 数 |
| `beta` | 差 1 単位あたりの、pair の得点の和の変化 |
| `se` | 標準誤差 (残差の分散から) |
| `ci95_low` / `ci95_high` | 正規近似の 95% 区間 (数十 pair では t 分布の区間より少し狭い) |
| `elo` と区間 | `beta` を 1 局の勝率 `0.5 + beta / 4` とみなした Elo 差 (勝率が 0〜1 を外れるときは `-`) |

bool の param では `beta` は「有効」と「無効」の差です。係数の param では差 1 単位あたりの値なので、
効果が線形とみなせる範囲の摂動幅で使います。摂動幅 `c_k` は spsa の既定の schedule では pair 数が進むと縮む
(`c_end` が終端の幅) ので、run の中で幅が変わることも踏まえて読みます。
2 つの param がいつも同じ向きに動いて効果を分けられないときはエラーにします。交互作用は推定しないので、当たりの付いた数件は通常の対局で個別に確かめます。
数十 pair では大きな効果の向きしか分かりません (1 pair の得点の和の標準偏差は 1.4 前後)。
