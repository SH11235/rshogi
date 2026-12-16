# tools の LayerStacks routing 対応

LayerStacks ネットは最大 64 bucket（PSQT 付きは最大 32）に対応します。`ls_bucket=` は最大 3 軸です。

native 評価経路で選べる mode は `progresskpabs`（tatara の f32）、`progresskpabsq16`
（Q16 係数を使う整数進行度）、`kingrank9` です。

## ヘッダに `ls_bucket=` があるネット

`preprocess_psv`、`rescore_psv`、`gensfen` の native backend、
`benchmark` の内部 API、`label_bench_positions`、`rescore_hcpe`、`yardstick_label`、
`verify_nnue_accumulator`、`ek_testset`、`nyugyoku_metrics` は、USI と同じ spec で
bucket を自動選択します。bucket mode、進行度 bucket 数、進行度係数のオプションは
すべて省略してください。`progresskpabs` を明示した場合も競合エラーになります。

`eval_sfens`、`nnue_saturation`、`bench_nnue_eval` もヘッダの spec を自動選択します。
`eval_sfens` では互換性のため、`--bucket-mode progresskpabs` を明示しても spec を使います。
ほかの mode や進行度 bucket 数・係数の指定は競合エラーになります。
`nnue_saturation` と `bench_nnue_eval` ではすべての routing オプションを省略してください。

spec のないネットでは、`eval_sfens` と `nnue_saturation` の `--bucket-mode` に
`progresskpabs`（既定）または `progresskpabsq16` を指定できます。

progress 係数は USI の `LS_PROGRESS_COEFF` と同じ f64 LE の progress.bin を指定します。
同じファイルから f32 の係数と、`round(w * 65536)` の Q16 係数の両方を作ります。
`progresskpabs` と `progresskpabsq16` は量子化境界で異なる bucket を選ぶことがあるため、
モデルの学習時と同じ mode を指定してください。
`verify_nnue_accumulator` が受け付ける f32 形式の係数ファイルは `progresskpabsq16` には使えません。

## progress 係数の保持と再読込み

係数はロードした値をメモリに保持し、実行中のファイル差し替えでは再読込みしません。
別の係数で処理するときは、対応する係数パスを指定してツールを再起動してください。
native探索はstackの生成・reset時に取得したsnapshotを使い、`gensfen`のbucket集計も
worker開始時の係数を保持します。係数の形式・CLI名・bucket計算式は変わりません。

## 起動時の設定条件

ヘッダに `ls_bucket=` がない LayerStacks ネットに適用します。

| mode | 格納 bucket 数 | 指定する routing bucket 数 | progress 係数 |
| --- | --- | --- | --- |
| `progresskpabs` | モデルによる | 1 以上、格納数以下で明示 | routing 数 1 では省略可、それ以外は必須 |
| `progresskpabsq16` | モデルによる | 1 以上、格納数以下で明示 | routing 数 1 では省略可、それ以外は必須（f64 形式） |
| `kingrank9` | 9 | 指定しない | 指定しない |

routing 数 1 でも係数ファイルを指定した場合は読み込みと形式検証を行います。
非 LayerStacks モデルに routing オプションを指定するとエラーになります。
学習時の routing 数を指定します。例えば格納 9、routing 8 なら bucket 0〜7 を使います。
rescore_psv、preprocess_psv、gensfen（native）は、指定した数が格納数より少ないときに両方の数を標準エラーに 1 行で表示します。
`--validate-only` では同じ内容を `warnings` に `routing_buckets_mismatch` として返します。
`rescore_psv` の互換オプション `--allow-routing-buckets-mismatch` を付けても格納数は超えられません。

mode・bucket 数・係数の要否を検証し、係数の読み込みに成功してから routing と係数を適用します。
設定エラーや係数の読み込みエラーでは、それまでの routing と係数を変更しません。
モデルのロードや FV_SCALE 設定まで含めて元に戻す保証ではありません。
`rescore_psv` の係数 SHA は、評価に使う係数と同じ読み込み済み bytes から計算します。

CLI 名は各ツールのドキュメントを参照してください。`ek_testset` と `nyugyoku_metrics` は
`--bucket-mode` で指定します（`ek_testset` は進行度の option だけを指定して省くと `progresskpabs`）。
