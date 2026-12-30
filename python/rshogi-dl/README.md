# rshogi-dl (Python)

rshogi の policy / value Transformer のモデル定義、有限回のshard学習、検証用の smoke・ONNX export・出力照合をまとめた
package です。import 名は `rshogi_dl`。

- 入力は engine が作る 96 個の token 列 (`stm-tokens-v1`) です。この package は SFEN を token に
  変換しません。token と合法手 label は engine 側の encoder が作ります。
- `trainer`は有限回の学習・held-out評価と再開を行い、`smoke`は小fixtureで接続を検証します。
  出力される checkpoint / ONNX は、棋力・探索品質の採用前の候補として全て `validation-only` と記録されます。
  モデル構成 (`initial` / `test`) も接続確認用で、強さや速度を保証するものではありません。
- NNUE の学習には使いません。

## 準備

Python 3.11 以上。専用の仮想環境に入れてください。PyTorch は CPU 版と CUDA 版で wheel の index が
違うので、先に単独で入れます。

```bash
cd python/rshogi-dl
python -m venv .venv && . .venv/bin/activate

# CPU 版
pip install -r requirements-torch.txt --index-url https://download.pytorch.org/whl/cpu
# CUDA 版を使う場合は、環境の CUDA に対応する index (https://download.pytorch.org/whl/<cuXXX>) を指定する

pip install -r requirements.txt
pip install --no-deps -e .
```

| package | 版 | 用途 |
| --- | --- | --- |
| torch | 2.14.0 | モデル・smoke・export |
| onnx | 1.23.2 | export した graph の検査と metadata |
| numpy | 2.4.6 | ONNX Runtime との受け渡し |
| onnxruntime | 1.24.1 | export 後の実行検査・出力照合 |
| cshogi | 1.0.4 | テストの参照実装のみ (`requirements-test.txt`) |

`python -m rshogi_dl.parity --provider cuda` を使う場合だけ、`onnxruntime` の代わりに同じ版の
`onnxruntime-gpu` を入れてください。

## 出力先

成果物 (checkpoint・report・ONNX) は環境変数 `SHOGI_DATA` の下の次の 2 か所にだけ書けます。

- `$SHOGI_DATA/runs/rshogi-dl/<run>/` — smoke の checkpoint と report
- `$SHOGI_DATA/dl/transformer-v1-validation/` — 検証用の ONNX

`SHOGI_DATA` が未設定のとき、上記以外の場所、repository の中、既に存在する path は拒否します
(上書きしません)。出力先は絶対 path で指定します。

## 入力 JSONL

1 行 1 局面の JSON です。小さな fixture と接続確認のための交換形式で、大量の教師データの保存形式
ではありません。reader は 1 行ずつ読み、同時に保持するのは 1 batch 分だけです。

```json
{"tokens": [0, 0, "... 96 個 ..."], "legal_labels": [59, 68], "policy": [[59, 3], [68, 1]], "value": 0.5}
```

| key | 内容 |
| --- | --- |
| `tokens` | 整数 96 個。位置ごとに許される ID の範囲が決まっている (下記) |
| `legal_labels` | その局面の全合法手の policy label (0..2186、重複なし、最大 593 個) |
| `policy` | `null`、または `[label, weight]` の空でない list |
| `value` | 手番側から見た期待スコア。勝ち 1.0 / 引き分け 0.5 / 負け 0.0 の範囲 `[0, 1]` |
| `ply` | 任意。局面の手数 (平手の初期局面が 1、0..65535)。1 つのファイルの行は全部持つか全部持たないか |

`policy` の規則:

- label は `legal_labels` に含まれるものだけ。重複不可。合法手に重み 0 を付けるのは可。
- weight は有限の非負の数で、合計が正であること。読み込み時に合計 1 へ正規化する。
- `null` は「この行は policy loss に使わない」という意味だけを持つ (終局とは限らない)。
  `null` の行に限り `legal_labels` は空でもよい。
- 空 list `[]` は不正。

次の行は読み込み時に error になります: key の過不足や重複、整数であるべき所の真偽値・小数・文字列、
`NaN` / `Infinity`、範囲外の ID、長すぎる行。`value` は読み込み時に単位を推測しません。評価値や
勝敗からの変換は fixture を作る側で済ませてください。

### token

| 位置 | 内容 | ID |
| --- | --- | --- |
| 0..80 | マス。`9 * (筋 - 1) + (段 - 1)`。後手番では盤を 180 度回す | 0 = 空、1..14 = 手番側の駒、15..28 = 相手の駒 |
| 81..87 | 手番側の持駒 (歩 香 桂 銀 角 飛 金) | `29 + offset + 枚数` |
| 88..94 | 相手の持駒 (同じ並び) | `74 + offset + 枚数` |
| 95 | 元の手番 | 119 = 先手番、120 = 後手番 |

駒の ID は 歩 1、香 2、桂 3、銀 4、角 5、飛 6、金 7、玉 8、と 9、成香 10、成桂 11、成銀 12、馬 13、
龍 14。持駒の offset は 歩 0、香 19、桂 24、銀 29、角 34、飛 37、金 40 で、枚数の上限は
18 / 4 / 4 / 4 / 2 / 2 / 4 です。手数・履歴・千日手の回数は入力に含みません。

### policy label

`81 * channel + 移動先` (移動先は token と同じ手番側視点のマス番号)。

| channel | 内容 |
| --- | --- |
| 0..9 | 移動方向: 上、左上、右上、左、右、下、左下、右下、桂左、桂右 (手番側から見た向き) |
| 10..19 | 上の 10 方向の成り |
| 20..26 | 打ち: 歩 香 桂 銀 角 飛 金 |

### 教師作成用のバイナリ出力

`cargo run --release -p rshogi-dl --example encode -- --training-binary` は、標準入力の SFEN と候補手を token と方策ラベルに変換します。入力は 1 行 1 局面で、SFEN の後ろにタブ区切りで USI 指し手を並べます。SFEN だけの行も受け付けます。候補手はその局面で合法である必要があり、入力順にラベルを返します。空白だけの行は読み飛ばします。候補手の重みと勝敗は呼び出し側で管理します。

標準出力は ASCII の 8 バイト `RSDLPV01` に続き、入力順に以下のレコードを繰り返します。`u16` はリトルエンディアンです。

| フィールド | 内容 |
| --- | --- |
| token | 96 バイト |
| 全合法手数 | `u16` |
| 入力候補手数 | `u16` |
| 全合法手ラベル | 全合法手数分の `u16`。JSON 出力の `labels` と同じ順序 |
| 入力候補手ラベル | 入力候補手数分の `u16` |

ストリームは末尾まで読み、encoder の終了コードを確認してから利用してください。オプションなしの `encode` は SFEN のみを受け付け、従来の JSON Lines を返します。

## HCPE3 から直接学習する

学習 CLI の `--train` に次の JSON manifest を指定すると、HCPE3 を
バッチ単位で読み込みます。`--validation` には評価用の shard を指定します。
encoder は `cargo build -p tools --no-default-features --release --bin hcpe3_to_dl_rows`
でビルドできます。`.hcpe3.xz` を読む場合は PATH に `xz` が必要です。

```json
{
  "format": "rshogi-dl-hcpe3-stream-v1",
  "encoder": "/path/to/hcpe3_to_dl_rows",
  "encoder_sha256": "<encoder の SHA-256>",
  "archives": [
    {"path": "/path/to/games.hcpe3.xz", "size": 123456}
  ],
  "protected_tokens": null,
  "heldout_modulus": 0,
  "seed": 42
}
```

manifest と教師ファイルは `SHOGI_DATA` 配下に置きます。`size` は原本のバイト数です（`.xz` は圧縮後）。
原本の内容は用意する側で確認してください。読み込み時にはサイズを照合し、読み込み前後にファイルの
識別情報や更新時刻の変化を検査します。原本の SHA-256 は計算しません。

各原本の `sha256` は省略できます。指定する場合は小文字の16進数64桁で記載します。
ブロック内の並べ替えと行数の記録には、指定した `sha256`、省略時には manifest に書かれた `path` の文字列から作った鍵を使います。
既存の manifest から `sha256` を削ると指紋が変わり、ブロック内の行順も変わり得るため、
再開時は manifest をそのまま使ってください。

アーカイブは配列の順に読み、
各ファイル内では固定サイズのブロックごとに seed を使って行を並べ替えます。
`heldout_modulus` に 2 以上を指定すると、対局キーの先頭 8 バイトを整数として読み、
指定値で割り切れる対局を学習から除外します。0 はこのフィルターを無効にします。
保護対象を対局単位で指定する場合、32 バイトの対局キーを連結したファイルの絶対パスと
SHA-256 を、任意の `protected_games` の `path`、`sha256` に指定します。
対局キーは開始 HCP に実着手の 16 bit コード（little endian）を連結したバイト列の SHA-256 です。
評価局面を除外するには、96 バイトのトークン列を連結したファイルの絶対パスと
SHA-256 を `protected_tokens` の `path`、`sha256` に指定します。
非合法な実着手を含む対局など、encoder が除外した対局はログに出ます。

学習は1周または `--max-steps` に達した時点で終了します。行はメモリで処理し、
学習データ全体の重複排除は行いません。再開時は同じ manifest とアーカイブを使い、
checkpoint に記録した学習行まで進めます。読み終えたアーカイブの行数を
manifest に隣接する `.counts` ディレクトリに保存し、再開時の読み飛ばしに使います。

任意の `interleave_archives`（1〜8、既定1）を増やすと、配列の隣り合う原本を一定数ずつ開き、
各原本から局面を取り出してブロック内で並べ替えます。先に混ぜたい教師源を同じ組に置いてください。
開くファイル数と展開の CPU 使用量が増えるので、読み込み速度と利用可能な資源に合わせて選びます。
再開時は完了した組を読み飛ばし、途中の組の並びを再現します。

全アーカイブを混ぜるには、フィルター適用後の行数を `archives` と同じ順序で
`archive_rows` に並べ、`shuffle_buffer_rows`（1〜2²⁸）と一緒に指定します。
行数は、`archive_rows` と `shuffle_buffer_rows` を除いた同じ manifest に対して
`python -m rshogi_dl.hcpe3_stream count-rows --manifest <manifest> --jobs <N>` で数えます
（原本を N 個ずつ並列に読み、`{"archive_rows": [...]}` を出力します）。
宣言と実際の行数の違いは、その原本を読み終えた時点で検出してエラーにします。
比例して読むため、多くの原本は学習の終盤まで読み終わりません。数え直さずに書いた値は使わないでください。
各アーカイブの残り行数に比例する確率で次の行を選び、バッファ内でさらに並べ替えます。
この設定では `interleave_archives` は省略するか 1 を指定します。
全アーカイブを同時に開くため、各アーカイブにつき encoder が 1 プロセス、
`.xz` では加えて xz が 1 プロセス動きます。バッファは 1 行あたり約 500 バイト
（合法手と方策候補の数で増えます）で、400 万行なら約 2 GB です。
最初の行はバッファを埋め終えてから出ます。
再開時は先頭から同じ順序を再現し、再開位置までの行を読み捨てます。読み捨ては Python の 1 プロセスで
行うため、98 原本・バッファ 400 万行の例では毎秒約 14 万行でした（4 億行目からの再開なら約 50 分）。

trainer に `--save-input-state` を指定すると、checkpoint ごとに乱数・原本ごとの残り行数と次の行の位置・
バッファの中身を `resume-*.input-state` として checkpoint の横に書きます。大きさはバッファ 1 行あたり
約 350 バイト（400 万行で約 1.4 GB）で、checkpoint ごとに 1 つ増えるので `--checkpoint-keep-latest` と
併用してください（消す checkpoint の状態も消します）。書き出しは学習のスレッドで同期に行い、その間は学習も
入力の先読みも止まります（100 万行で約 3 秒、400 万行で約 12 秒の見込み）。書けなかった場合は警告して
状態なしで続けます。この file がある checkpoint から再開すると、バッファを読み戻し、各原本をその位置から
開いて続けます。encoder が `--skip-games` を持てば読み飛ばしは原本ごとの encoder が並列に行い、
持たなければ Python が行の中身を作らずに飛ばします。file が無い・manifest と合わない場合は読み捨てに戻ります。

任意の `value_eval_weight`（0〜1、既定0）を設定すると、手番側の対局結果と
局面評価から換算した勝率を混合します。重み0.333では対局結果の係数が0.667です。
`value_eval_scale`（既定0.0013226）は評価値に掛ける sigmoid の係数です。
`archives` の各要素でも `value_eval_weight` と `value_eval_scale` を個別に指定でき、
省略したキーは manifest 全体の設定を引き継ぎます。対局結果のない原本は `"value_eval_weight": 1` で評価値だけを使えます。
この場合も結果欄には引き分け（0）などの有効な値を入れてください。範囲外の値だと変換が止まります。
`policy_temperature`（既定1）は訪問数の `1 / temperature` 乗を正規化します。
0を指定すると訪問数が最大の候補を1手選び、同数の場合は記録順の先頭を選びます。
`auxiliary_targets`（既定 false）を true にすると、変換ツールに `--auxiliary-targets` を渡し、
相手の次の手・終局までの手数・終局理由を batch に載せます。補助出力のあるモデルの学習で使います。
PSV manifest から参照する場合、PSV の行は補助の教師の無い行として損失から外れます。

## PSV を学習ストリームで直接読む

`--train` に次の manifest を渡すと、既存の GCT の HCPE3 学習行に PSV の価値専用行を混ぜられます。
`--validation` には従来と同じ GCT の held-out shard を指定します。PSV は学習側だけに読み込みます。
局面単位で評価集合を分離する場合は、held-out 局面を含まない PSV を使ってください。
encoder は `cargo build -p tools --no-default-features --release --bin psv_to_dl_rows` でビルドできます。

```json
{
  "format": "rshogi-dl-psv-stream-v1",
  "encoder": "/path/to/psv_to_dl_rows",
  "encoder_sha256": "<encoder の SHA-256>",
  "inputs": [
    {"path": "/path/to/shuffled.psv", "size": 2000000000000}
  ],
  "score_label": "single",
  "value_eval_weight": 1.0,
  "value_eval_scale": 0.0016666666666666668,
  "hcpe3_manifest": "/path/to/gct-train.json",
  "psv_fraction": 0.1,
  "seed": 42
}
```

両方の manifest と教師ファイルは `SHOGI_DATA` 配下に置きます。`inputs` は読み込み順に並べ、
`size` には元ファイルのバイト数を書きます。PSV は事前にシャッフルし、学習から再開まで同じファイルを
保持してください。encoder の SHA-256、PSV のサイズとファイルの識別情報、HCPE3 manifest の識別情報を
照合します。PSV 本体の全件ハッシュは取りません。

`psv_fraction` は混合後の全学習行に占める PSV の比率（0 より大きく 1 未満）です。
各バッチの終わりで累積が `N` 行なら、そこまでの PSV は `floor(N × psv_fraction)` 行です。
バッチごとの端数は次のバッチへ持ち越し、バッチ内での配置は `seed` とバッチの開始行から決めます。
各教師の中の順序は保ちます。HCPE3 の読み方、フィルター、比例混合とシャッフルの設定は参照先の manifest に従います。
混合学習は HCPE3 の 1 周または `--max-steps` で終了し、必要な PSV 行が足りなければエラーになります。
PSV だけで学習する場合は `hcpe3_manifest`、`psv_fraction`、`seed` の 3 項目を省略します。

checkpoint は PSV を何行消費したかを記録します。再開時は行番号をファイルとバイト位置へ換算して直接 seek し、
PSV の既読行の変換をやり直しません。HCPE3 側の再開は参照した manifest の従来の方式に従います。

`score_label` は必須です。単一ラベルは `single`、dual-label は `dual-base`、`dual-dl`、`dual-gated`
から選びます。詳細は [変換ツールの文書](../../crates/tools/docs/psv_to_dl_rows.md) を参照してください。
`value_eval_weight` の既定は 1 で、手番側の score から作る勝率だけを使います。対局結果が全行 0 の
PSV では 0 が引き分けと区別できないため、重みを下げると価値目標が 0.5 に引っ張られます。
`value_eval_scale` の既定は `1/600` です。NNUE の評価値の尺度が違う場合は教師に合わせて指定してください。
`dual-gated` は base score と DL score に同じ `value_eval_scale` を使うため、ラベル間で尺度が異なると入玉行の換算がずれます。

`policy` を省略すると PSV 行は `policy: null` 相当です。主方策、補助方策、方策エントロピーの各項は方策教師のある行だけで計算します。
価値の項は全行を使います。CUDA Graph は固定サイズの混合バッチにも使えます。方策教師の行数はバッチごと・micro-batch ごとに
違っていてよく、勾配累積の有無にかかわらず同じ graph を再生します。端数バッチや方策教師が 0 行の更新は eager で処理します。

### 学習中に PSV の方策教師を付ける

PSV manifest に次の `policy` オブジェクトを追加します。`model` は必須で、他の項目は省略できます。
encoder は `cargo build -p tools --no-default-features --features dlshogi-onnx --release --bin psv_to_dl_rows` で作り、
manifest の `encoder_sha256` にはそのバイナリの SHA-256 を設定します。

```json
{
  "model": "/path/to/shogi-data/nnue/default.onnx",
  "routes": ["padding:1=/path/to/shogi-data/nnue/alternate.onnx"],
  "top_k": 16,
  "temperature": 1.0,
  "batch_size": 256,
  "read_rows": 1024,
  "gpu_id": 0,
  "dump_hcpe3": "/path/to/shogi-data/teachers/train-policy.hcpe3"
}
```

`routes` は先に一致した条件が優先されます。条件・モデル形式と訪問数の定義は
[psv_to_hcpe3_policy](../../crates/tools/docs/psv_to_hcpe3_policy.md) と共通です。
`temperature` は ONNX ロジットに適用し、保存した訪問比を学習に使います。GCT 側の `policy_temperature` は引き続き GCT にだけ適用されます。
合法手のない PSV 行は価値専用となり、方策教師がある PSV 行と GCT 行は同じ CUDA Graph の重み付けを使います。
manifest の方策設定と使用モデルの SHA-256 は再開時の入力照合に含まれます。既定モデルと全ルートに自己完結した ONNX が必要です。外部データを参照するモデルは manifest の検査で拒否されます。

`dump_hcpe3` を使う場合は `inputs` に PSV を 1 個指定し、出力先は `SHOGI_DATA` 以下の既存ディレクトリに置きます。ダンプを作成する実行では、HCPE3 と付属の `.hcpe3.json` の両方に未使用の出力名が必要です。
PSV の全行をバッチへ取り込んだ時点で、HCPE3 と付属 JSON を公開します。
公開を待つ時間に上限はありません。ストレージの応答待ちなどで encoder が生きたまま停止すると、学習もその場で待ち続けます。公開通知を受け取った後、encoder の終了待ちには 60 秒の上限があります。
`--max-steps` や GCT の終了を含め、全行を読み終える前に停止すると、`.partial-…` 名の一時ファイルが残ることがあります。HCPE3 の完成名は公開したファイルにだけ付きます。
PSV カーソルが 0 より大きい checkpoint からの再開では方策付けを続け、ダンプの作成は省略します。
そのため、先頭からの 1 回の読み込みで完成した HCPE3 を再利用できます。

通常は `gpu_id` に学習と同じ CUDA の可視デバイス番号を指定します。CUDA EP のアリーナ上限と TensorRT ビルダーのワークスペース上限は既定では指定しません。
使用するモデル、ルート、`batch_size` で学習と同時に動かし、ピーク VRAM を実測してから `cuda_arena_mib` やバッチ幅を調整してください。ルートごとのバッチをまとめるには `read_rows` を調整します。
TensorRT を使う場合は `tensorrt: true` を指定でき、`tensorrt_cache` と `tensorrt_workspace_mib` も使えます。
アリーナ外の VRAM と各設定の詳細は [変換ツールの文書](../../crates/tools/docs/psv_to_dl_rows.md#gpu-メモリ) を参照してください。

## shard の作成と読み込み

HCPE3 の訪問数付き教師は、Rust の変換ツールから直接 shard にできます。

```bash
cargo build -p tools --no-default-features --release --bin hcpe3_to_dl_rows
python -m rshogi_dl.sharded convert-hcpe3 \
  --encoder target/release/hcpe3_to_dl_rows \
  --source "$SHOGI_DATA/teachers/dl/games.hcpe3" \
  --output "$SHOGI_DATA/teachers/dl/games-shards" \
  --compression-level 3
```

`--pipeline-writer` を付けると、専用スレッドが1 shardを書き込む間に次のshardを組み立てます。出力の順序とデータ形式は同じです。
`--auxiliary-targets` を付けると、各 shard に補助の教師の配列（`opponent_labels`・`moves_left`・`end_flags`）を足します。
held-out shard をこの形で作ると、補助出力の検証指標も記録します。全体シャッフル（`shuffle_dataset`）はこの配列を扱えません。

`--source` を繰り返すと、指定順に各ファイルを読みます。訪問数を合法手内の教師分布に正規化し、
手番から見た勝敗を value 教師とします。対局別の分割や重複排除を行う場合は
`rshogi_dl.hcpe3_rows.iter_frames` で対局キーを確認してから学習行を選べます。
[Rust 変換ツールと出力形式](../../crates/tools/docs/hcpe3_to_dl_rows.md)

方策を教師に使わず、価値だけを使う場合は、Rust 変換ツールの出力
（補助ターゲットなしの `RSDLHC01` / `RSDLHC02`）を JSONL に変換できます。

```bash
python -m rshogi_dl.hcpe3_jsonl "$SHOGI_DATA/runs/rshogi-dl/games.rows" \
  --output "$SHOGI_DATA/runs/rshogi-dl/games-value-only.jsonl" --value-only
```

`--value-only` では `policy` だけを `null` にし、合法手ラベルや学習用の価値は変えません。
省略すると方策も残ります。出力は既存の `sharded convert` に渡せます。

入力には、生成元が正常終了してから変更していないファイルを指定してください。
入力末尾に完了マーカーがないため、対局の境界で途切れた未完了ファイルは見分けられません。
入力全体の検証と出力の書き込みが完了してから、ハードリンクで新しい出力名を作ります。
保存先はハードリンクに対応する必要があり、既存ファイルは上書きしません。

生成済みの NPY shard は Zstandard で可逆圧縮できます。圧縮形式を使う環境では
`pip install zstandard==0.25.0` または `rshogi-dl[compression]` を導入してください。

```sh
python -m rshogi_dl.sharded compress \
  --source "$SHOGI_DATA/teachers/dl/<dataset>" \
  --output "$SHOGI_DATA/teachers/dl/<compressed-dataset>"
python -m rshogi_dl.sharded verify --data "$SHOGI_DATA/teachers/dl/<compressed-dataset>"
```

圧縮レベルは既定3で、`--level` で変更できます。元の shard を保持したまま別ディレクトリへ出力し、
全 shard の変換が完了してから manifest を公開します。配列、行順、分割情報、論理内容 digest は同じです。
学習では圧縮側のディレクトリを通常の入力として指定できます。途中再開では開始時と同じデータセットを指定してください。

新規作成時は `convert` に `--compression-level 3` を指定すると、圧縮 shard を直接書き出せます。
`convert_jsonl` と `convert_records` では `compression_level=3` を指定します。指定がなければ既定の NPY 形式です。

変換プログラムからは `rshogi_dl.sharded.convert_records` に行の iterable を渡せます。
行は JSONL と共通の形式で、同じ検証と重みの正規化を経て shard に保存されます。

### 複数入力をまたぐ全量シャッフル

`shuffle_dataset` は指定した全入力から学習行を取り出し、seed で決めた一つの順序に並べて圧縮 shard を作ります。
生の `.hcpe3`、`.hcpe3.xz`、HCPE3 直接入力用 manifest、既存の学習 shard ディレクトリを指定できます。
Zstandard 用に `pip install -e '.[compression]'` を使い、`hcpe3.xz` を読む環境では PATH に `xz` を用意してください。

```bash
python -m rshogi_dl.shuffle_dataset \
  --encoder target/release/hcpe3_to_dl_rows \
  --seed 12345 \
  --output "$SHOGI_DATA/teachers/dl/shuffled-train" \
  "$SHOGI_DATA/teachers/dl/games-a.hcpe3" \
  "$SHOGI_DATA/teachers/dl/games-b.hcpe3.xz"
```

元の直接入力で評価用局面の除外や混合価値を指定している場合は、その HCPE3 manifest を入力に渡します。
原本ファイルを直接列挙する場合は `--value-eval-weight`、`--value-eval-scale`、`--policy-temperature` で教師を指定できます。
既存 shard は保存済みの教師ラベルをそのまま使います。複数の入力の分割名は揃えてください。
同じ局面が入力に複数あれば、その出現回数を保持します。

変換中は圧縮した一時区画を出力と同じ階層に置きます。`--work` で作業ディレクトリを指定できます。
中断した場合は同じコマンドを再実行すると、読み込み済みの入力と書き込み済みの shard を再利用します。
入力 shard の配列の checksum は照合せず、再開時に書き込み済みの shard を再展開することもありません。
内容を検査するには `python -m rshogi_dl.sharded verify --data <dataset>` を使ってください。
POSIX 環境では出力先へ保存済みの区画を一時領域から順次解放します。Windows では完了まで一時区画を保持します。
中断後に再開する場合は作業ディレクトリと出力先を両方保持してください。
ファイル記述子の上限が小さい環境では `--partition-bits 7` などで同時書き込み数を減らせます。
区画数を変えても同じ seed と入力順に対するシャッフル結果は同じです。
変換の完了後は `trainer --train` に出力ディレクトリを指定します。学習時はシャッフル済みの順序で順次読み込みます。
同じ入力と seed で再学習する場合は出力を共有でき、新しい順序を使う場合は別の seed と出力先を指定します。
`source_name` と `source_size` には入力の名前とバイト数を指定します。入力の安定性は呼び出し元で保証してください。

JSONL の検証・Python record の作成を毎 epoch 繰り返す代わりに、検証済みの入力を NumPy 配列の shard に変換できます。変換は全行を一度検証し、最大 `--shard-records` 行ずつ保存します。既定4096行、上限65536行で、入力全体をメモリに読みません。

```bash
python -m rshogi_dl.sharded convert \
  --source fixture.jsonl \
  --output "$SHOGI_DATA/teachers/dl/<dataset>" \
  --shard-records 4096 \
  --teacher-kind synthetic-validation-targets \
  --split fixture-only --training-status validation-only

python -m rshogi_dl.sharded verify --data "$SHOGI_DATA/teachers/dl/<dataset>"
```

dataset の出力先は `$SHOGI_DATA/teachers/dl/<dataset>/` または `$SHOGI_DATA/runs/rshogi-dl/<run>/` に限ります。絶対 path を指定し、repository・worktree 内や既存 path への出力は拒否します。`manifest.json` は全 shard の保存後に公開します。変換に失敗して manifest がない directory は未完了であり、reader は受け付けません。自動再開・上書きはしないため、別の新規出力先を使ってください。

入力JSONLは通常ファイルに限り、変換中は変更しないでください。開始時とmanifest公開直前のファイル識別子・byte数・更新時刻・metadata変更時刻を照合し、変更された場合は公開しません。manifestには入力の`source_size`と読み取った`source_records`を記録します。

各配列・metadata・一時manifestはflushとfsyncを行い、manifestをatomic renameで公開します。POSIXではshardとdatasetのdirectoryもfsyncし、ファイルシステムがdirectory fsyncを提供しない場合は失敗します。Windowsでは標準Python APIでdirectoryの永続化を確認できないため、file fsyncとatomic renameまでが保証範囲です。Windowsでコピーしたdatasetや電源断後のdatasetは、利用前に`verify`で検査してください。

| shard 内の配列 | 保存形式 |
| --- | --- |
| tokens | uint8 `[N, 96]` |
| values / policy_present | float32 `[N]` / bool `[N]` |
| legal_offsets | uint64 `[N+1]` |
| legal_indices / policy_targets | uint16 / float32 の一次元配列。各行の合法手分だけ格納 |

policy target は合法手の元の並びで合計1に正規化します。`policy=null` の行は `policy_present=false`、targetは0で、合法手が空の行も保持します。各行593手分の領域をファイルに確保する形式ではありません。global manifest は件数とshard数を保持し、個々のファイル情報とSHA-256は各shardのmetadataへ保存します。

配列はconverterが書くNPY 1.0形式です。readerは最大1024 bytesのheaderを先に検査し、期待するshape・dtype・C順序・ファイル長が一致してからmappingを作ります。空の合法手配列でも、headerに書かれた件数から先にメモリを確保しません。

```python
import os
from pathlib import Path
from rshogi_dl.sharded import iter_batches

dataset = Path(os.environ["SHOGI_DATA"]) / "teachers" / "dl" / "<dataset>"
for batch in iter_batches(dataset, batch_size=128, drop_last=False):
    print(batch.tokens.shape)
```

reader はshardを順番に開き、NPYはread-only mmap、圧縮形式は1 shardずつメモリに展開し、shard境界を跨いでJSONL readerと同じ`Batch`を作ります。batchの上限は16384行です。末尾は`drop_last=True`で捨てられます。返したbatchは次の読込で書き換わりません。並べ替えやworker・GPU転送は行わず、CPU tensorを返します。

このreaderの対象はconverterが生成した、変更されないdatasetです。既定ではheader・shape・dtype・file sizeと読込中の置換・変更を検査し、全sampleの再検証や全ファイルのhash scanを毎epoch行いません。配布・コピー後に全ファイルを検査するときは`verify`、または`iter_batches(..., verify_hashes=True)`を明示してください。使用中のshardを編集・削除・置換せず、新しいdatasetを別directoryに生成してください。

`teacher_kind`・`split`・datasetの`training_status`は利用者が明示する出自で、未指定は`unknown`です。`training_status`は`unknown`または`validation-only`を指定できます。converterは実教師の品質を推測せず、変換成功は学習データの品質採用を意味しません。上の例は合成fixtureであり、モデル・checkpointの`validation-only`という状態は変更しません。

manifest の `dataset_content_sha256` は、shard 順の metadata digest（各配列の checksum を含む）を
生成時にまとめた値です。入力の識別のために全 shard 一覧を保持する必要はありません。
`verify` は配列 checksum とこの digest を照合します。通常読込は生成後に変更しない契約に従い、全件 scan を省きます。

## モデル

既定では token の埋め込み (語彙 121) と位置の埋め込み (96) を足し、pre-LayerNorm の encoder を通します。
既定の attention は全 96 token 間の双方向です。既定の構成は畳み込みを使いません
(`--model-config` の `ffn_depthwise_conv_kernel` で FFN に盤上の畳み込みを足せます)。
残差畳み込みでは、持駒と手番の埋め込みの和を各マスに足します。encoder を挟む場合、attention の対象は盤上の 81 token だけです。

| 構成 | 層 | 幅 | head | FFN |
| --- | --- | --- | --- | --- |
| `initial` | 4 | 128 | 4 | 512 |
| `test` | 2 | 32 | 4 | 128 |

- policy: マス token 0..80 に共有の線形層 (幅 → 27) を掛け、`[B, 81, 27]` を channel が先に来る
  `[B, 2187]` に並べ替えます。
- value: 既定では末尾の手番 token から 1 個の logit を出します。残差畳み込みでは各マスを 27 次元に射影し、81 マス分を並べて value を読み出します。学習時は logit のまま BCE に渡し、ONNX では
  sigmoid を付けて `[0, 1]` にします。
- 既定で無効の読み出し・入力の設定 (`--model-config`): `value_mean_readout` は value を encoder の全 token の平均から
  読みます。`policy_hidden_layer` は policy の線形層の前に幅を保つ線形層と `dense_activation`（既定は GELU）を挟みます。
  `input_conv_kernel` (K) は埋め込みの後のマス token を 9×9 に並べ、全 channel の K×K の畳み込みを残差として
  足してから encoder に入れます。どれも出力の形は変わりません。
- loss: policy は合法手の中だけで softmax を取る soft-target cross entropy (`policy` が `null` で
  ない行の平均)、value は BCE。両者を 1:1 で足します。全行が `null` の batch では policy loss は 0 です。

### 利き・局面全体の特徴

`--model-config` の `attack_features` と `position_features` で、token に追加の特徴を足せます。
2 つは別々に有効にでき、どちらも有効にした直後の出力は追加の無い構成と同じです (射影を 0 から始めます)。
特徴は学習中に token から作り、engine は同じ値を `rshogi-core` の利きから作ります
(`src/rshogi_dl/token_features.py`)。

- `attack_features`: マスごとに、そのマスに利いている駒の種類 (自分・相手 各 14)、利きの数
  (自分・相手、5 で頭打ち)、そのマスの駒に相手の利きがあるか、相手の利きがあって自分の利きがないか、その駒が
  歩以外の相手の駒 2 枚以上に利いているかを表します。マス token に足します。
- `position_features`: 王手、入玉宣言に要る点数 (自分・相手)、駒の点数 (大駒 5・他 1、玉を除く盤上と持駒、
  自分・相手)、引き分けまでの手数 (50 で頭打ち)。元の手番の token に足します。

`position_features` では、宣言の点数と引き分けまでの手数を学習の設定 `--entering-king-rule`
(既定 `CSARule27`) と `--max-game-ply` (既定 512) と行の手数から作ります。どちらも教師を作った対局の
規則 (引き分けになる手数の上限と入玉宣言の規則) に合わせてください。駒落ちの規則 (`CSARule24H`・
`CSARule27H`) では、engine と同じく盤上と持駒の合計点から上手の必要点を下げます。

行の手数は HCPE3 の行、`psv_to_dl_rows` が `--with-ply` で書く PSV の行 (学習ストリームは常に付けて
読みます)、`"ply"` を持つ JSONL の行と、それらから作った shard・全量シャッフルの shard が持ちます。
手数を持たない古い形式の行と shard は手数の分からない行 (0) として、引き分けから遠いとみなします。
engine では `EnteringKingRule` と `MaxMovesToDraw` を学習時と揃えてください。

`--init-weights` には、追加の特徴を持たない同じ構成の checkpoint も渡せます。その重みを読み、
特徴の射影は 0 のまま始めるので、読んだ直後の出力は元のモデルと同じです。

### attention の実行方式

`SquareTransformer(config, attention_backend="sdpa")` は PyTorch の
`scaled_dot_product_attention` を使います。既定の `"explicit"` は QK の積・softmax・V との積を
個別に計算します。どちらも encoder の全 token 間の双方向 attention で、dropout は使いません。
SDPA の実際の kernel は device・dtype・PyTorch の設定に依存します。

この指定は実行方式だけを変え、model config・parameter 名・checkpoint の形式は共通です。
同じ重みを両方式へ `load_state_dict` できます。checkpoint の読込時は既定の `"explicit"` に戻るので、
SDPA を使う側でモデルを構築して重みを読み込んでください。SDPA のモデルも ONNX export 中は
標準の MatMul / Softmax で書き出し、動的 batch・metadata の検査を維持します。export 後のモデルの
実行方式は変わりません。

`collate` と sharded reader の `Batch` は、policy 対象行を CPU で抽出した `policy_rows` を持ちます。
この昇順 int64 Tensor は他の batch Tensor と同じ device へ転送してください。既存の 6 引数だけで
`Batch` を構築した場合は `policy_rows=None` となり、loss が従来どおり `policy_present` から抽出します。
各 step で `optimizer.zero_grad(set_to_none=True)` を呼ぶと、全行に policy が無い batch では policy
head の勾配が `None` のままとなり、その更新や AdamW の weight decay・状態更新を行いません。

## 有限回の shard 学習と再開

`trainer` は shard を逐次読み、指定回数の更新試行と held-out 評価を行います。学習データと検証データは別 directory に置いてください。実教師では `teacher_kind` と `split` の明示が必要で、未知の出自や検証用 fixture を使うときは `--validation-only` を指定します。変換成功や loss の低下だけで棋力・探索品質が確認されたとは扱わないため、出力モデルは引き続き `validation-only` です。

```bash
python -m rshogi_dl.trainer \
  --train "$SHOGI_DATA/teachers/dl/<train>" \
  --validation "$SHOGI_DATA/teachers/dl/<validation>" \
  --run-dir "$SHOGI_DATA/runs/rshogi-dl/<run>" \
  --config initial --max-steps 1000 --batch-size 128 \
  --learning-rate 0.001 --weight-decay 0 --seed 0 \
  --device cuda --attention-backend sdpa --precision bf16 \
  --validation-batches 0 --checkpoint-every 250 --log-every 100
```

上の精度・実行方式は指定例です。使用するGPUで正当性と性能を確認して選んでください。CPUでは`--device cpu --precision fp32`を使い、CUDAを指定して実行できなければCPUへ切り替えず失敗します。合成fixtureでは`--validation-only`を追加してください。

| option | 内容・既定値 |
| --- | --- |
| `--max-steps` | 必須。batch の更新試行数。1 以上の整数。AMPでskipした試行も数える |
| `--batch-size` | 1更新試行あたりの行数。1..4096、既定128。epoch末尾の小さいbatchも使用 |
| `--gradient-accumulation-steps` | 1更新試行あたりのmicro-batch数。1..64、既定1。`--batch-size` を割り切る値。例えば4096行を16分割すると256行ずつ順逆伝播する |
| `--config` | モデルのプリセット。`initial` または `test` |
| `--model-config` | `layers`、`width`、`heads`、`ffn_width` を含む JSON object。`"packed_qkv": true` で Q・K・V の射影を1回の線形演算にまとめる。`"qk_norm": true` で注意の内積の前に Q と K をヘッドごとに RMS で割り、学習する重み（Q 用・K 用それぞれヘッドの次元の長さ、全ヘッド共通、初期値 1）を掛ける。この重みが注意のスコアの上限を決めるので、正の weight decay と使うときは `--selective-weight-decay` で外す。連結 Q・K・V の bias 勾配の融合（`--fuse-packed-qkv-bias-gradient`）は `qk_norm` では使われず、通常の packed attention で計算する。`"relative_position_bias": true` で、盤上の 2 マスの筋の差・段の差（17×17 = 289 通り）で引く値を注意の softmax 前のスコアに足す。値は層ごと・ヘッドごとに学習し（初期値は標準偏差 0.02 の切断正規分布）、持駒・手番の token との組には足さない。Muon では AdamW 側で更新し、`--selective-weight-decay` では weight decay を掛けない。`--fuse-packed-attention` とそれを前提にするオプション（`--fuse-packed-attention-backward`、`--tile-packed-attention-*`、`--fuse-packed-qkv-bias-gradient`）は相対位置の bias と併用できない。ONNX では層ごとに定数の加算 1 個になる |
| `--selective-weight-decay` | 1 次元以下の parameter（bias・正規化の重み・Q と K の正規化の重み）と位置埋め込み・盤全体の埋め込みの乗算ゲートと加算ゲート・相対位置バイアスの表・回転の周波数・FFN の盤上の畳み込みの重みに weight decay を掛けない。AdamW か Muon で、正の `--weight-decay` と併用する |
| `--attention-backend` | `explicit` / `sdpa`。既定explicit |
| `--execution` | `eager` / `compile` / `cuda-graph` / `cuda-graph-fused-norm`。既定eager。compileとgraph記録の初回費用も学習時間に含む |
| `--compile-mode` | `default` / `reduce-overhead` / `max-autotune` / `max-autotune-no-cudagraphs`。既定default。非defaultはcompile時だけ指定可 |
| `--compile-ffn` | 学習時の満杯batchでFFNのCUDA kernelを探索。既定は無効 |
| `--compile-residual-conv` | `--execution cuda-graph` で残差畳み込みの stage を個別にコンパイルする。既定は無効 |
| `--fuse-ffn-expand-bias-gradient` | FFNのGELU逆伝播に展開射影のbias勾配の部分和を融合する。幅256・FFN幅1024・micro-batch256で、`--compile-ffn` と `--fuse-norm-cast` が必要。`linear_bias=true` と GELU が必要で、入れ子と FFN 内の畳み込みには使えない。丸め順が変わる場合がある。既定は無効 |
| `--lookup-ffn-gelu-derivative` | FFN逆伝播でBF16の入力に対応するGELU微分をFP32の表から読む。`--fuse-ffn-expand-bias-gradient` が必要で、表に256 KiBのGPUメモリを使う。既定は無効 |
| `--compile-attention` | 学習時の満杯batchでAttentionの射影を含む演算のCUDA kernelを探索。既定は無効 |
| `--fuse-norm-cast` | attention残差側のLayerNormまたはRMSNormの出力を同じ処理内でBF16にする。既定は無効 |
| `--fuse-attention-residual-norm` | 幅128、192、224、256、320、384、512のAttention残差加算とLayerNormの順伝播・逆伝播にCUDA Tritonを使う。`--fuse-norm-cast` が必要。丸め順が変わる場合がある。既定は無効 |
| `--fuse-final-residual-norm` | 幅128、192、224、256、320、384、512の最終FFN残差加算と出力LayerNormを順伝播・逆伝播で融合する。`--fuse-norm-cast` が必要。丸め順が変わる場合がある。既定は無効 |
| `--fuse-ffn-residual-norm` | 幅128、192、224、256、320、384、512の学習で、ブロック間のFFN残差加算とLayerNormの順伝播・逆伝播を融合する。既定は無効 |
| `--fuse-ffn-residual-norm-backward` | FFN残差LayerNormの入力勾配とweight・bias勾配の部分和を融合する。`--fuse-ffn-residual-norm` が必要。丸め順が変わる。既定は無効 |
| `--fuse-packed-attention` | 連結 QKV・ヘッド幅 32・SDPA で Attention を融合する。NVIDIA CUDA、Triton、BF16、融合 AdamW、`cuda-graph` または `cuda-graph-fused-norm` が必要。`rotary_position_2d` と `gated_attention` は併用できる。`nested_blocks` では内側のヘッド幅が 32 であること。`smolgen` では `--tile-packed-attention-forward` と `--tile-packed-attention-backward` の両方が必要。`smolgen` では端数のバッチを通常の Attention 層で計算する。`whole_board_channels`、`residual_conv_blocks`、`hand_token_pool`、`relative_position_bias`、`move_geometry_bias`、`loop_steps`、`hl_gauss`、補助出力（`soft_policy_head`、`opponent_policy_head`、`moves_left_head`、`game_end_head`）とは併用できない。既定は無効 |
| `--fuse-packed-attention-backward` | Q・K・Vの勾配でAttentionのスコアを共有します。`--fuse-packed-attention`、Ampere以降、ブロック当たり64 KiB以上の共有メモリが必要。既定は無効 |
| `--tile-packed-attention-backward` | 逆伝播で96トークンを64行と32行に分けてパディングを省きます。`--fuse-packed-attention-backward` が必要。丸め順が変わる場合があります。既定は無効 |
| `--tile-packed-attention-short-key-first` | Attentionの逆伝播で32行側のK・V勾配を先に確定する。`--tile-packed-attention-backward` が必要。丸め順が変わる。既定は無効 |
| `--tile-packed-attention-forward` | 順伝播で96トークンを64行と32行に分けてパディングを省きます。`--fuse-packed-attention` が必要。丸め順が変わる場合があります。既定は無効 |
| `--fuse-packed-qkv-bias-gradient` | Attention逆伝播に連結QKV射影のbias勾配の部分和を融合する。幅256・micro-batch256・2層以上で、Attention順逆のタイル化、`--fuse-ffn-residual-norm`、`--compile-attention` が必要。`linear_bias=true` が必要で、入れ子・2 次元回転・`gated_attention` には使えない。端数 micro-batch と `smolgen` を使わない先頭層は通常経路を使う。丸め順が変わる場合がある。既定は無効 |
| `--prefetch-input` | CUDA Graph学習で次のbatchをCPUで先読みし、固定バッファ経由でGPUへ非同期転送する。既定は無効 |
| `--save-input-state` | 比例混合の HCPE3 入力（PSV に混ぜる場合を含む）で、checkpoint の横に読み出しの状態を書く。再開時の読み捨てを省く。既定は無効。再開時にも切り替えられ、状態の file がある checkpoint からの再開では指定が無くても使う |
| `--precision` | `fp32` / `tf32` / `fp16` / `bf16`。既定fp32。FP16はGradScalerを使用 |
| `--fused-optimizer` | CUDAのfused AdamWを明示選択。既定は無効 |
| `--optimizer` | `adamw`（既定）/ `nadam` / `sgd` / `muon` / `batched-muon`。NAdam と SGD は CPU と CUDA の eager 実行に対応。NAdam は weight decay を勾配から分離し、momentum decay は0.004。SGD の weight decay は勾配に加える |
| `--learning-rate-step STEP:RATE` | 更新試行を STEP 回終えた直後に学習率を RATE に下げる。たとえば `--learning-rate-step 10000:0.0005 --learning-rate-step 20000:0.00025`。同じ設定で途中再開でき、Muon 併用時は両 optimizer の学習率を同じ比率で下げる。学習ログの learning_rate は直近の更新試行に適用された値 |
| `--betas BETA1 BETA2` / `--epsilon EPS` | AdamW と NAdam の moment 係数と分母の安定化定数。既存の `--adamw-betas` と `--adamw-epsilon` も使用できる。Muon 併用時は AdamW 側に適用 |
| `--sgd-momentum M` / `--sgd-nesterov` | SGD の momentum（0以上1未満、既定0）と Nesterov 加速。Nesterov 加速には正の momentum が必要 |
| `--clip-grad-norm N` | 逆伝播後に全パラメータの勾配を L2 ノルム N でクリップ。0 で無効 |
| `--model-config` の `"soft_policy_head": true` | 学習用の補助方策ヘッドを追加する。既定は無効。ONNX は主方策と価値の 2 出力。 |
| `--model-config` の `"ffn_only_layers": [2, 4, 6]` | 指定した層から attention と対になる正規化を除き、FFN とその正規化・残差加算だけを残す。層番号は 0 始まりで重複なく昇順に並べ、少なくとも 1 層は attention を残す。`nested_blocks`、`loop_steps`、モデルの拡張とは併用できない。既定は空配列で無効 |
| `--model-config` の `"residual_conv_blocks": N` | 0（既定）で無効。正の整数で 3×3 の入口と N 個の残差ブロックを使う。持駒と手番の埋め込みの和を全マスに足し、盤上の 81 token を処理する。価値は各マスを 27 次元に射影し、全マスを並べて読み出す。ONNX では BatchNorm を直前の層に融合し、Conv は 2N+1 個になる。層の配置と制約は下記を参照 |
| `--model-config` の `"hand_token_pool": true` | 埋め込みと入力畳み込みの後で持駒の 7 token を自分と相手で別々に合計し、それぞれ 1 token にまとめる。入力は変えず、encoder は盤上 81、持駒 2、手番 1 の 84 token を使う。`relative_position_bias`、`rotary_position_2d`、`move_geometry_bias`、`smolgen`、`nested_blocks`、`loop_steps`、`--fuse-packed-attention`、`--fuse-ffn-expand-bias-gradient` とこれらに依存する設定は併用できない。既定は無効 |
| `--model-config` の `"ffn_depthwise_conv_kernel": K` | FFN の活性化の後の中間層を 9×9 の盤に並べ、channel ごとの K×K の畳み込み (bias なし、盤の外は 0) を掛けてから射影する。K は 17 以下の奇数、0 (既定) で無効。持駒・手番の token は畳み込まない。重みは中央だけ 1 の恒等写像から始める。Muon では AdamW 側で更新し、`--selective-weight-decay` では weight decay を掛けない。`--fuse-ffn-expand-bias-gradient` とは併用できない。ONNX では層ごとに Conv が 1 個 |
| `--model-config` の `"value_mean_readout": true` | value head の入力を末尾の手番 token から encoder の全 token の平均に替える。重みの形は変わらない。既定は無効 |
| `--model-config` の `"policy_hidden_layer": true` | policy の線形層 (`policy_head`) の前に、マスごとの幅 → 幅の線形層と `dense_activation`（既定は GELU） (`policy_hidden`) を挟む。`policy_hidden` は `policy_head` の群に入り、方策教師の無い更新では勾配を持たない。Muon では AdamW 側で更新する。`expand` とは併用できない。既定は無効 |
| `--model-config` の `"input_conv_kernel": K` | 埋め込み (追加の特徴を含む) の後、最初の層の前にマス token を 9×9 に並べ、全 channel の K×K の畳み込み (bias なし、盤の外は 0) を残差として足す。持駒・手番の token は通さない。K は 9 以下の奇数、0 (既定) で無効。重みは 0 から始めるので、有効にした直後の出力は畳み込みの無い構成と同じ。重みは `input_conv` の群に入り、Muon では AdamW 側で更新する。`expand` とは併用できない。ONNX では Conv が 1 個増える |
| `--model-config` の `"rotary_position_2d": true` | 注意の Q と K の次元の組を、マスの筋・段 (盤の中央が原点) と学習する周波数 (層・ヘッド・組ごとに筋方向と段方向の 2 つ) の内積の角度だけ回す。持駒・手番の token は回さない。ヘッドの幅は 4 の倍数が必要。周波数は組の半分を幾何級数の大きさでヘッドごとに向きを変えて、残り半分をそれと直交する向きに置いて始める。Muon では AdamW 側で更新し、`--selective-weight-decay` では weight decay を掛けない。`--fuse-packed-qkv-bias-gradient` とは併用できない。既定は無効 |
| `--model-config` の `"opponent_policy_head": true`・`"moves_left_head": true`・`"game_end_head": true` | 学習用の補助出力を、それぞれ相手の次の手（2187 ラベル、次の手番の側の向き）・終局までの手数・千日手と入玉宣言で終わるかとして追加する。既定は無効。教師は `auxiliary_targets` の HCPE3 ストリームか `--auxiliary-targets` の shard が必要で、次の手や対局の情報が無い行（最後の手、PSV の行）は損失から外す。ONNX は主方策と価値の 2 出力。ブロック単位のコンパイル・融合 forward とは併用できない |
| `--opponent-policy-loss-weight W`・`--moves-left-loss-weight W`・`--game-end-loss-weight W` | 補助出力の損失係数。既定はそれぞれ 0.15・0.1・0.1。終局までの手数は 20 手を 1 とする尺度の Huber 損失（閾値 0.5）、終局理由は 2 出力の BCE の平均。学習ログに `opponent_policy_loss`・`moves_left_loss`・`game_end_loss`、補助の教師を持つ検証データでは `opponent_policy_ce`・`moves_left_mae`（手数）・`game_end_bce` を記録する。勾配を蓄積するときは、補助の損失を micro-batch ごとの教師のある行数の比で重み付けする。ただし CUDA Graph で蓄積するときは micro-batch で等分して重み付けし、教師のある行数の比を使うのは graph の最初の数更新 (warm-up) だけ |
| `--soft-policy-weight-scale S` | 補助損失の係数は `S × --policy-loss-weight`。S は正で既定は 8。`--extra-metrics` と補助ヘッドを併用すると、係数を掛ける前の損失を学習ログの `soft_policy_loss` と検証の `soft_policy_ce` に記録する |
| `--policy-loss-weight W` / `--value-loss-weight W` | 学習損失の方策・価値の係数。両方の既定は1。価値の係数は正とし、方策の係数を0にすると方策ヘッドは更新しない。評価は重み付け前の値を記録 |
| `--warmup-steps` | 最初の指定回数で学習率を線形に上げる |
| `--cosine-end-step` | warmup 後から指定回まで cosine 減衰する。段階減衰との同時指定は不可 |
| `--cosine-min-ratio` | cosine 減衰後に維持する学習率の倍率。既定は 0.1 |
| `--linear-decay-start-step S` / `--linear-decay-end-step E` | 試行 S の後から学習率を線形に下げ、試行 E で 0 に届く直前の値（`--learning-rate` の 1/(E−S)）で終える。S は warmup 以上、総試行数は E 以下。cosine 減衰・段階減衰との同時指定は不可 |
| `--branch-from RESUME_CHECKPOINT` | 再開用ファイルの重み・optimizer・入力位置から、新しい run として続ける。`--resume` との同時指定は不可（下記） |
| `--init-weights CHECKPOINT` | export checkpoint の重みから、入力の先頭で新しい run を始める。`--resume`、`--branch-from` との同時指定は不可（下記） |
| `--weight-average {swa,ema}` | 更新後の重みを等重み平均（SWA）または指数移動平均（EMA）。既定は無効 |
| `--weight-average-start-step STEP` / `--weight-average-every N` | 最初に採取する更新試行番号と、それ以降の採取間隔。既定は両方1 |
| `--ema-decay RATE` | EMA が保持する直前の平均の重み。範囲は0以上1未満、既定0.999 |
| `--policy-entropy-weight W` | 方策教師付きの行で、合法手上の予測エントロピーの W 倍を方策損失から引く。既定0で無効。ログの `policy_loss` はエントロピーを引く前の交差エントロピー |
| `--muon-learning-rate` | `muon` / `batched-muon` の学習率。両方式で必須 |
| `--fuse-muon-symmetric-polynomial` | `batched-muon` のNewton–Schulz反復で、対称な二次項のタイルを再利用する。短辺256・長辺が32の倍数の行列が対象。NVIDIA CUDA compute capability 8.0以上とTritonが必要。丸め順が変わる場合がある。既定は無効 |
| `--threads` | CPU thread数、既定1 |
| `--validation-batches` | held-out先頭batchの上限、既定32。0は全件評価 |
| `--checkpoint-every` | 中間 checkpoint の試行間隔。既定 0 は最終状態のみ。保持数を指定しない場合は中間が最大 8 個 |
| `--checkpoint-keep-latest N` | 直近 N 個の中間 checkpoint を保持する。新しい checkpoint の保存完了後に古いものを削除する。最終 checkpoint は別に保存する |
| `--checkpoint-pin-step STEP` | 直近 N 個の範囲を外れても STEP の中間 checkpoint を保持する。複数指定可。STEP は総試行数未満の正の保存間隔の倍数で、`--checkpoint-keep-latest` が必要 |
| `--log-every` | `metrics.jsonl`への記録間隔。既定100 |
| `--extra-metrics` | 検証の一致率・エントロピー・KL と学習ログのノルムを追加する。既定は無効。再開時にも切り替えられる |
| `--deterministic` | 決定的アルゴリズムを要求。CUDAでは起動前に`CUBLAS_WORKSPACE_CONFIG=:4096:8`等を設定 |

次の `--model-config` の項目はいずれも `packed_qkv`、`sdpa`、`cuda-graph` と併用できます。
Q・K・V の連結の有無で重みのキーが変わるため、再開時には同じ設定を使ってください。
RMSNorm と入れ子でも `cuda-graph-fused-norm`、`--compile-ffn`、`--compile-attention` が使えます。
`--fuse-attention-residual-norm`、`--fuse-ffn-residual-norm`、`--fuse-final-residual-norm` は pre-norm の LayerNorm 専用です。
入れ子では attention が内側にしかなく、残差が BF16 のため、FP32 の残差を必要とする `--fuse-attention-residual-norm` は使えません。
ブロック間と最後の残差加算は外側の幅で対応を判定します。入れ子で `--fuse-ffn-residual-norm` とその逆伝播の融合を使うには外側が 2 層以上必要です。
内側は BF16 の残差を保ち、attention 直後の加算と正規化は `cuda-graph-fused-norm` でコンパイルします。

| 項目 | 既定値 | 効果 |
| --- | --- | --- |
| `smolgen` | `false` | 全 token（残差畳み込みでは 81 マス）からヘッドごとに token 間のスコアを生成し、softmax の直前に加算。最終射影の初期値は `fan_in_uniform` では 0 |
| `ffn_activation` | `"gelu"` | `"mish"` で Mish を使う。`"swiglu"` では up に SiLU(gate) を掛ける。up と gate の両方に `ffn_width` を使うため、FFN のパラメータ数と計算量は GELU の約 1.5 倍。同じ計算量で比べるなら `ffn_width` を 2/3 にする |
| `norm` | `"layernorm"` | `"rmsnorm"` で幹の正規化を RMSNorm にする。`--ort-fusion` との併用は不可。Q と K の正規化は `qk_norm` で別に指定する |
| `linear_bias` | `true` | `false` で出力ヘッドを含む全線形層から学習する bias を除く |
| `gated_attention` | `false` | 出力射影の前に、各 query の入力から求めた sigmoid ゲートを各ヘッドの SDPA 出力に要素ごとに掛ける。通常の線形層の初期化を使い、固定オフセットを加えないため、有効にした直後から出力が変わる |
| `nested_blocks` | `0` | `2` または `3` で各層の残差経路内に指定個数のブロックを置く。ヘッド数を保ち、幹と FFN の幅を半分にする。元のヘッド幅と FFN 幅は偶数、2 次元回転を併用する場合は元のヘッド幅が 8 の倍数であること |
| `dense_activation` | `"gelu"` | 盤全体の埋め込み、方策と価値、補助ヘッドの活性化。`"mish"` も選べる。FFN は別に設定し、smolgen は SiLU 固定 |
| `norm_placement` | `"pre"` | `"post"` では attention と FFN の各残差加算後に正規化し、幹の末尾の正規化を省く |
| `norm_epsilon` | `1e-5` | 全 LayerNorm の ε。0 より大きく 1 未満の浮動小数。`rmsnorm` では変更不可 |
| `residual_depth_scaling` | `false` | 各更新に (2 × 層数) の −1/4 乗を掛け、V・attention 出力・FFN の初期分散に (8 × 層数) の −1/4 乗を掛ける。`fan_avg` が必要 |
| `weight_init` | `"fan_in_uniform"` | `"fan_avg"` では線形層を入出力幅に応じた切断正規分布で初期化。残差畳み込みの 3x3 は対象外。盤全体の射影と smolgen は一様分布、bias と追加特徴の射影は 0 |
| `whole_board_channels` | `0` | 正なら盤上の駒と持駒を全マス分に射影し、各マスの駒・持駒・手番と連結。マスごとのゲートと FFN を通して 81 token にする。値は射影後のマスごとの幅 |
| `hand_count_broadcast` | `false` | 両者の持駒を枚数のしきい値で 76 次元に表し、0 初期化の線形層を通して全マスに加算。歩は 18 枚まで区別。持駒と手番には加算せず、入力畳み込みと持駒の集約より前に適用 |
| `smolgen_channels` / `smolgen_hidden` / `smolgen_codes` | `4` / `64` / `16` | token ごとの圧縮幅、中間幅、ヘッドごとの射影前の幅。いずれも正の整数 |
| `smolgen_norm` | `false` | smolgen の各 SiLU の後に LayerNorm を掛ける |
| `smolgen_shared_projection` | `false` | smolgen の最後の射影を全層で共有 |
| `value_square_channels` | `0` | 正なら各マスを指定幅に写し、81 マスを連結して幅 128 の中間層を通す。`value_mean_readout` と併用不可 |
| `from_to_policy` | `false` | 移動先から各方向を見て最初の駒との内積を使い、成りには移動先ごとの補正を加える。打ちは持駒との内積、81・84 token では移動先の射影。`policy_hidden_layer` と併用不可 |

`whole_board_channels` を使う場合も入力は 96 token です。`value_square_channels` を正にするか
`value_mean_readout` を有効にしてください。`attack_features`、`position_features`、`hand_token_pool`、
`hand_count_broadcast`、`input_conv_kernel`、`relative_position_bias`、`rotary_position_2d`、
`move_geometry_bias`、`moves_left_head`、`game_end_head` と、96 token 固定の
`--fuse-packed-attention`、`--fuse-ffn-expand-bias-gradient` は使えません。

`smolgen_*` の変更には `smolgen` が必要です。共有射影、盤全体の埋め込み、post-norm、
`residual_depth_scaling` はそれぞれ `loop_steps`、`nested_blocks` と併用できません。
Mish と post-norm は `--compile-ffn`、`--compile-attention`、`cuda-graph-fused-norm` に対応します。
post-norm では `--fuse-norm-cast` と `--fuse-*-residual-norm` を無効にしてください。
`expand` は持駒の加算に対応します。Mish や、この表の `dense_activation` 以降で
`hand_count_broadcast` 以外の設定を変更した構成には対応しません。

補助方策の目標は、合法手内で正規化した教師確率 `p` に対し、各合法手で
`q_i = (p_i + 1e-7)^(1/4) / Σ合法手 (p_j + 1e-7)^(1/4)` とする。
教師に 1 手だけを記録した one-hot の局面でも、他の合法手に正の質量を配る。
非合法手と padding の質量は 0 で、方策教師のない行は補助損失の平均から除く。

補助ヘッドを使える実行方式は trainer の `eager`、`compile`、素の `cuda-graph`。
`cuda-graph-fused-norm`、ブロック別コンパイル（`--compile-attention`、`--compile-ffn`、`--compile-residual-conv`）、
packed attention や norm の融合、およびそれらに依存するオプションとの併用は設定エラーになる。
モデル設定は run 開始時に指定する。
`--resume` と `--branch-from` はモデル設定の一致を要求するため、既存の run に後から補助ヘッドを追加することはできない。
`run_smoke` と `run_benchmark` は補助ヘッドを有効にしたモデル設定を受け付けない。

warmup・cosine・線形減衰の回数は、再開前のバッチも含めて数える。warmup なしの場合、cosine 減衰は最初のバッチから適用する。CUDA Graph で学習率を連続変更する場合は AdamW か `batched-muon` を使う。このとき `batched-muon` は学習率を device 上の値として掛けるため、warmup・cosine・線形減衰を指定しない実行とは Muon の更新の丸めがわずかに異なる。

順序は dataset の行順で、暗黙の shuffle はしません。epoch 末尾から先頭に戻り、設定した optimizer と一定の learning rate で更新します。`metrics.jsonl` には loss、実 optimizer 更新数、policy head の更新数、AMP skip 数、epoch と sample cursor を記録します。policy のない batch では policy head の更新数は増えません。SGD 以外の optimizer では、2 つの更新数は 16,777,216 で頭打ちになり、超えた分は AMP skip 数に加わります。学習と `step` には影響しません。毎 step の全 parameter コピーや CPU への loss 同期は行いません。出力先は最初から `$SHOGI_DATA/runs/rshogi-dl/` 配下の新規 directory で、既存 run や checkpoint を上書き・削除しません。

残差畳み込みだけを使う場合は、たとえば `{"layers":0,"width":32,"heads":1,"ffn_width":1,"residual_conv_blocks":4}` と指定します。
`layers=0` では `heads` と `ffn_width` を 1 に固定し、`norm`、`norm_placement`、`norm_epsilon`、`residual_depth_scaling`、`ffn_activation` は既定値を使います。モデルの attention 用の設定や `--compile-ffn`、`--compile-attention` は使えません。
学習時の `attention_backend`（`--attention-backend`）は `explicit` と `sdpa` のどちらを指定しても、attention 層がないため計算は変わりません。
`layers` が正なら N を `layers` で割り切れる数にし、残差ブロック N / `layers` 個ごとに encoder を 1 層置きます。
畳み込みだけの場合も混合構成でも、`hand_count_broadcast` は持駒と手番の埋め込みを足す前にマスへ加算します。`from_to_policy` の打ちは移動先の射影を使います。価値の活性化は ReLU に固定し、`dense_activation` の変更には `from_to_policy`、`policy_hidden_layer`、`moves_left_head`、`game_end_head` のいずれかが必要です。

残差畳み込みは `whole_board_channels`、`value_square_channels`、`input_conv_kernel`、`ffn_depthwise_conv_kernel`、`hand_token_pool`、`value_mean_readout`、`nested_blocks`、`loop_steps`、`ffn_only_layers`、`cuda-graph-fused-norm`、`--fuse-packed-attention`、`--fuse-ffn-expand-bias-gradient` と併用できません。`expand` の変換元にも変換先にも指定できません。
勾配累積では BatchNorm の統計を micro-batch ごとに更新するため、同じ更新行数でも分割の仕方によって結果が変わります。

`--compile-residual-conv` には正の `residual_conv_blocks` が必要です。各 encoder の直前にある残差ブロックのまとまりを 1 stage とし、最初の stage には入口も含めます。畳み込みだけなら幹全体が 1 stage です。満杯の学習 micro-batch でだけコンパイルした処理を使い、端数、統計の再計算、検証、ONNX 出力には通常の演算を使います。混合構成では pre-norm と post-norm のどちらでも SDPA、`packed_qkv`、`--compile-ffn`、`--compile-attention` を併用できます。再開時は同じ設定を指定します。

ブロック別コンパイルは `soft_policy_head`、`opponent_policy_head`、`moves_left_head`、`game_end_head`、`loop_steps`、`hl_gauss`、`move_geometry_bias` と併用できません。

`muon` と `batched-muon` は CUDA・BF16・`--fused-optimizer` を指定して使います。attention と FFN の 2 次元の重み、残差畳み込みの入口と各ブロックの 3×3 の重みは Muon で更新します。盤全体の埋め込みでも、FFN の 2 次元の重みには Muon を使います。それ以外の埋め込み（盤全体の全結合、マスの射影、乗算・加算ゲートを含む）・正規化・bias・各ヘッドは AdamW で更新します。`batched-muon` は同じ形状の行列でNewton–Schulz反復をまとめます。再開時は同じ方式と学習率を指定します。

`reduce-overhead`と`max-autotune`はCUDA graphを要求するcompile modeで、CPUでは拒否します。この2つをCUDAで使うときは更新試行の境界をcompilerへ通知します。`default`と`max-autotune-no-cudagraphs`はCPU compileでも使えます。compile時はmodelだけをcompileし、lossやoptimizer更新は通常の実行経路です。

`--execution cuda-graph` は `--device cuda --precision bf16 --fused-optimizer` と併用します。設定batchサイズを満たし、各micro-batchの合法手列が512以下の更新が対象です。方策を付けた PSV または PSV と HCPE3 の混合 manifest では、更新全体に方策教師が1行以上あれば、教師あり行の数が変わっても同じgraphでリプレイできます。全行に方策教師があるbatchも対象です。その他の入力では全行に方策教師がある更新が対象です。

対象の更新を4回実行して準備します。cuDNN の実行計画を再利用できるよう、準備時と記録時の逆伝播は同じスレッドで実行します。勾配累積時はmicro-batchの順逆伝播と勾配加算を繰り返しリプレイし、optimizer更新を一度リプレイします。累積なしでは学習更新全体を一度にリプレイします。端数batchなど条件を満たさない更新はeagerで実行します。記録は実行開始・再開ごとに作り直します。reportの`cudagraphs_requested`は要求した設定を示し、`cuda_graph_replayed_steps`はこの実行区間でgraphを使用した更新数を示します。
開始・再開後の最初の256更新を終えた時点で、graphを使用した更新が準備の4回を除く252回の半分（126回）に満たなければ、標準エラーに一度だけ警告を出して学習を続けます。

CUDA Graph の両実行方式では、`report.json` の `resolved_execution` に設定サイズの micro-batch で選ぶ経路を記録します。
`attention` と `ffn` は演算の種類、`attention_compiled` と `ffn_compiled` はコンパイルの有無を示します。
残差畳み込みでは `residual_conv_compiled` が stage のコンパイルの有無を示します。`layers=0` では attention・FFN・残差加算と正規化の項目を省きます。
`attention_residual_norm`、`ffn_residual_norm`、`final_residual_norm` と入れ子の `inner_attention_residual_norm` は
通常演算（`native`）、コンパイル（`compiled`）、専用カーネル（`kernel`）のいずれかです。
Muon では対象行列数（`muon_matrices`）と対称行列カーネルを使う行列数（`muon_symmetric_matrices`）も記録します。

`--execution cuda-graph-fused-norm` は上記と同じ条件で、attention直後の残差加算とLayerNormまたはRMSNormもInductorでまとめます。起動時にコンパイルがかかるため、学習時間全体で効果を確認してください。評価・ONNX出力には通常のモデル演算を使います。

`--compile-ffn` は上記2つのCUDA Graph実行方式で併用できます。設定micro-batchサイズを満たす学習入力に対してFFNをコンパイルし、カーネル候補を計測します。端数micro-batchのFFN、評価およびONNX出力は通常の演算を使います。短い学習では初回の探索費用が大きくなるため、実データの全体時間で選んでください。途中再開では同じ `--compile-ffn` 設定を指定します。

`--compile-attention` は両方のCUDA Graph実行方式で使えます。満杯の学習micro-batchでQKV射影から出力射影までをコンパイルします。端数micro-batch、評価、ONNX出力には通常の演算を使います。初回の追加入力処理に時間がかかるため、長い学習で全体時間を比較してください。`--compile-ffn` と併用でき、途中再開では同じ `--compile-attention` 設定を指定します。

`--fuse-norm-cast` は `--execution cuda-graph-fused-norm` で、FFNへの入力を正規化の融合処理内でBF16にします。残差の型は変えません。`--compile-ffn` と併用でき、途中再開では同じ設定を指定します。

`--fuse-ffn-residual-norm` は幅128、192、224、256、320、384、512の連結QKVで、`--execution cuda-graph-fused-norm` とNVIDIA CUDA向けTritonを使用する学習で有効です。FP32のFFN残差加算と次ブロックのLayerNormをまとめます。正規化出力を使う射影が1つならBF16で返します。複数の射影で使う場合は、入力勾配をFP32で加算できるようにFP32で返し、射影ごとにBF16に変換します。評価とONNX出力には通常の演算を使い、途中再開では同じ設定を指定します。

`--prefetch-input` は両方のCUDA Graph実行方式で使えます。Graphの対象外となるbatchは通常の転送を使います。途中再開で切り替えられます。

最終`report.json`の学習時間・samples/sはデータ供給、転送、更新と途中の記録・checkpoint保存を含み、setupと最終held-out評価は別時間です。held-outのpolicy CEはpolicyがある行、value BCEとBrierは全行で重み付き集計します。全行policyなしなら`policy_ce=null`です。有限windowを使った値はその先頭windowの評価であり、全datasetの品質を代表するとは限りません。

`--extra-metrics` を指定すると、検証の `policy_accuracy` は全 2187 ラベル、`legal_policy_accuracy` は合法手内での top-1 と、教師の重みが最大の手との一致率です。予測・教師とも同点なら最小ラベルを選びます。`policy_entropy` と `policy_target_entropy` は合法手内での予測・教師のエントロピー（自然対数）、`policy_kl` は教師から予測への KLです。いずれも方策教師のある行だけを数え、該当行が 0 件なら `null` です。方策教師のある行で、非合法手を含むどれかのラベルの予測が非有限なら検証はエラーになります。

[dl_accuracy](../../crates/tools/docs/dl_accuracy.md) は実際に指した手を正解にします。方策の一致率を同じ基準で比較できるのは、教師がその実着手 1 手だけで、採点する行が同じ場合です。BF16 で検証すると予測が同点になる手が増え、選ばれる手が変わることがあります。

`value_accuracy` は全行を数え、予測・教師ともに 0.5 以上を正とします。勝敗教師では勝ちと引き分けが正です。探索値を混ぜた教師では、保存されている混合後の値を使います。`value_entropy` と `value_target_entropy` はそれぞれ予測と教師を二値分布と見たときの平均エントロピーです。

`metrics.jsonl` の `weight_norm` は更新後の全パラメータの L2 ノルムです。`--log-every` の倍数のステップでは、そのバッチのクリップ前の勾配の L2 ノルムを `gradient_norm` に記録します。勾配のないパラメータは除き、AMP のスケールを除いた値が非有限なら `null` を記録します。追加計測には、ログを出すステップで全パラメータを走査する費用と、検証で全ラベルの有限性・一致率や分布の指標を集計する費用がかかります。CUDA Graph と勾配クリップを併用すると、クリップ前のノルムも graph 内で毎回計算します。

勾配累積はmicro-batchの勾配とlossを行数で重み付けして平均します。方策lossはmicro-batchごとの教師あり行で平均するため、その行数が異なる場合は一括計算と値が異なります。学習率、重み平均、ログ、checkpointの間隔は更新試行数で指定します。

再開は別の新規runへ保存します。再開と枝分かれには保存時と同じ `--batch-size` と `--gradient-accumulation-steps` を指定します。累積設定のないcheckpointは1として扱います。

```bash
python -m rshogi_dl.trainer \
  --train "$SHOGI_DATA/teachers/dl/<train>" \
  --validation "$SHOGI_DATA/teachers/dl/<validation>" \
  --run-dir "$SHOGI_DATA/runs/rshogi-dl/<resumed-run>" \
  --resume "$SHOGI_DATA/runs/rshogi-dl/<run>/resume-final.pt" \
  --config initial --max-steps 2000 --batch-size 128 \
  --learning-rate 0.001 --weight-decay 0 --seed 0 \
  --device cuda --attention-backend sdpa --precision bf16 \
  --validation-batches 0 --checkpoint-every 250 --log-every 100
```

`max_steps`は再開後の総試行数です。model・学習設定・dataset指紋・実行ライブラリ版を照合し、不一致なら更新前に失敗します。再開時は総試行数、checkpoint の保存間隔・保持設定、log 間隔、入力先読みを変更できます。保持設定の対象は再開先の run で新たに保存する中間 checkpoint です。再開状態にはmodel、AdamW、GradScaler、定数learning rateのscheduler状態(null)、進捗、Python/NumPy/TorchとCUDA runのGPU RNGを保存します。sample cursorから対象shardへ直接進み、既読行を読み捨てません。checkpointはfsync後にatomic renameし、POSIXではdirectoryもfsyncします。Windowsの保証範囲はfile fsyncとatomic renameまでです。

`--branch-from` は、幹の run の optimizer と入力位置を引き継ぎ、学習率を下げ切る枝を作るときなどに使う。照合は `--resume` と同じだが、学習率の予定（warmup・cosine・段階減衰・線形減衰）と重みの平均の設定は変えられる。`--learning-rate` 自体は幹と同じ値を指定する。枝は保存されていた重みの平均を引き継がず、指定した設定で新たに平均を始める。枝で平均を使うときは `--weight-average-start-step` を分岐の試行数より後にする。枝の run は通常の `--resume` で再開できる。

`--init-weights` は、HCPE3 manifest のデータをもう一度先頭から読むときなど、`checkpoint.pt` または `checkpoint-averaged.pt` の重みだけを引き継いで新しい run を始めるときに使う。モデル設定は checkpoint と一致させる。optimizer は新規に作るため、`--warmup-steps` の指定を勧める。この run も自身の再開用ファイルから `--resume` で再開できる。

```bash
python -m rshogi_dl.trainer ... \
  --run-dir "$SHOGI_DATA/runs/rshogi-dl/<branch-run>" \
  --branch-from "$SHOGI_DATA/runs/rshogi-dl/<trunk-run>/resume-0000400000.pt" \
  --linear-decay-start-step 400000 --linear-decay-end-step 440000 --max-steps 440000
```

FP16 の scaler は `growth_factor=2.0`、`backoff_factor=0.5`、`growth_interval=2000` に固定し、再開時も一致を要求します。動的に変わる scale と growth tracker は checkpoint から復元します。

dataset 指紋は生成済み manifest の内容 root を使い、通常の run/resume で全 shard・全 sample を走査しません。dataset は使用中に変更しないでください。train/validation の path・指紋に加えて `dataset_content_sha256` が同じ場合も拒否します。並べ替えや shard の分け方が異なる dataset 間の局面・対局の重複検出は行わないため、game 単位で分割した独立 held-out を dataset 作成側で用意してください。

`resume-final.pt` は再開専用です。別に保存する `checkpoint.pt` は既存の `export` と `parity` CLI で読める v1 形式で、元の reader の契約は変更しません。最終の model・optimizer 検査後、held-out 評価より先に両 checkpoint を保存します。評価に失敗して `report.json` が書かれない場合も、保存済み状態から再開できます。同一環境の CPU で中断前後の model/AdamW/cursor/RNG が一致することをテストしています。CUDA や異なる hardware・実行方式を跨いだ bit 一致を保証するものではありません。

SWA または EMA を有効にすると、最初の採取点で平均を初期化し、以降は設定した間隔で学習直後の重みを加えます。FP16 の AMP が更新をスキップした試行も間隔に含め、採取点ではその時点の重みを使います。平均のためにモデル重み1組分のメモリを追加で使います。再開時は同じ平均化設定を指定します。標本が1つ以上ある場合は、最後の採取点の番号を持つ推論用 `checkpoint-averaged.pt` と、同じ held-out で測った `averaged_validation` を追加します。平均化前の重みも `checkpoint.pt` と `validation` で確認できます。

残差畳み込みでは、平均した重みを読み込んでから BatchNorm の統計を再計算し、`checkpoint-averaged.pt` を保存して検証します。通常の `checkpoint.pt` には学習中の統計を保存します。再計算用に直近の学習入力を CPU と再開用ファイルに保持します。容量は 65,536 行を micro-batch の倍数に切り上げた行数です。古い行から順に使い、末尾の端数は除きます。全体が 1 micro-batch に満たない場合は全行を使います。筋の反転を有効にした場合は、先頭を 0 行目として奇数行を反転します。`--branch-from` では入力の保持も空から始めます。

### 小さいモデルの重みから大きいモデルを始める

`python -m rshogi_dl.expand` は export checkpoint の重みを、層・幅・FFN 幅を増やした構成の export checkpoint に
写します。写した直後の policy・value (補助の出力を含む) は元のモデルと同じです (float の丸めの差を除く)。
出力を `--init-weights` に渡し、`--model-config` には出力の構成 (標準出力の JSON の `model_config`) を指定します。

```bash
python -m rshogi_dl.expand \
  --checkpoint "$SHOGI_DATA/runs/rshogi-dl/<small-run>/checkpoint-averaged.pt" \
  --output "$SHOGI_DATA/runs/rshogi-dl/<large-run>-init/checkpoint.pt" \
  --layers 12 --width 384 --ffn-width 1536 --seed 0
```

| 引数 | 内容 |
| --- | --- |
| `--layers` / `--width` / `--ffn-width` | 新しい大きさ。省略した項目は元と同じ |
| `--heads` | 頭の数。省略時は頭の幅 (`width / heads`) を元と同じにする数 |
| `--seed` | 増えた部分の初期値の乱数の種 (既定 0) |

- 足した層は末尾に置き、attention の出力射影と FFN の出力の射影を 0 にして、残差に何も足さない状態で始めます。
- 増えた attention の頭・FFN の中間・value などの head の中間は、入力側を新しい初期値、出力側を 0 にします。
- 残差の幅を増やすと、残差に書く重み (埋め込み・特徴の射影・attention と FFN の出力の射影) を
  `sqrt(新しい幅 / 元の幅)` 倍し、増えたチャネルを 0 にします。LayerNorm の場合だけ倍率を掛ける前に
  幅方向の平均を引きます。正規化の重みは同じ倍率で割ります。
  幅を変えないときは元の重みをそのまま写します。
- 縮小、頭の幅の変更、追加の構造 (`packed_qkv`・`qk_norm`・補助の出力・追加の特徴など) の切り替えは、
  出力を保てないか別の作業になるので拒否します (終了コード 2、何も書きません)。
  `policy_hidden_layer` と `input_conv_kernel` を使う元の構成も拒否します。

### 同じプロセスで複数の学習を実行

同じ形状のモデルで短いseed探索を繰り返す場合は、`trainer` の引数配列を実行順に並べたJSONファイルを使えます。各ジョブに個別の `--run-dir` を指定します。

```bash
python -m rshogi_dl.train_many jobs.json
```

各学習は通常の `trainer` と同じ checkpoint と report を出力し、標準出力に完了したジョブのJSONを順に書きます。失敗時はそのジョブで停止します。同じプロセスではコンパイラとGPUメモリのキャッシュが後続ジョブに残るため、GPUの予約メモリが増える場合があります。

## smoke

```bash
python -m rshogi_dl.smoke \
  --data fixture.jsonl \
  --run-dir "$SHOGI_DATA/runs/rshogi-dl/<run>" \
  --config initial --seed 0
```

CPU・1 thread・seed 固定で、16 step × batch 8 の更新を 1 回だけ行います (step 数と batch は固定で、
変更する flag はありません)。fixture は 8 行以上必要で、8 の倍数に満たない末尾は使いません。足りない
分は先頭から読み直します。

次を全て満たしたときだけ `checkpoint.pt` と `report.json` を書き、終了 code 0 を返します。

- 全 step の loss と勾配が有限
- 埋め込み・attention・FFN・LayerNorm・policy head・value head の各 group に非 zero の勾配が届き、
  値が更新された
- 最初の batch の loss が更新前より下がった
- 保存した checkpoint を読み直すと同じ出力になる

loss の低下は接続の確認にだけ使います。学習の品質を示すものではありません。

## 学習更新の性能計測

```bash
python -m rshogi_dl.benchmark \
  --data fixture.jsonl --config initial --device cuda \
  --execution eager --precision fp32 --batch-size 32 \
  --warmup 5 --steps 20 --window-batches 4 --threads 1 --seed 0 \
  --input-mode resident \
  --output "$SHOGI_DATA/runs/rshogi-dl/<run>/benchmark.json"
```

計測専用で、checkpoint は保存しません。JSON を標準出力へ出し、`--output` を指定した場合は新規の
JSON にも書きます。成果物の保存先・上書き拒否は smoke と同じです。`validation-only` の小さな
fixture での処理時間であり、学習品質や棋力を示しません。

- `--attention-backend explicit|sdpa`: 同じ重みで attention の実行方式を比較します。
- `--execution eager|compile`: `compile` は `torch.compile` を使います。対象は `--compile-scope` で指定します。
  optimizer は別の `--optimizer-execution` で指定します。startup と warmup の時間を別に記録します。初回コンパイルは
  最初のモデル呼出しで発生し、warmup を行う場合はその時間に含まれます。
  `--warmup 0` なら初回実行・optimizer 状態の初期化も計測区間に含みます。
- `--compile-mode default|reduce-overhead|max-autotune|max-autotune-no-cudagraphs`:
  `--execution compile` の実行方式を指定します。既定は `default`。`reduce-overhead` は CUDA Graphs を
  要求し、`max-autotune-no-cudagraphs` は CUDA Graphs を要求せず演算 kernel を探索します。
  `max-autotune` は両方を要求します。非既定 mode を eager に渡すと error になります。
  CUDA Graphs を要求する 2 mode は `--device cuda` が必須です。CPU で CUDA を代替しません。
  各更新の前に graph の反復境界を示します。JSON の `cudagraphs_requested` は設定上の要求であり、
  実際に graph が使われたことは示しません。適用可否や実 kernel は profile で確認してください。
  探索・コンパイル・graph 記録は初回実行を含む startup / warmup (warmup 0 なら計測区間) に入るため、
  安定後の throughput と合わせて評価してください。optimizer はこの mode の対象外です。
- `--compile-scope model|model-loss`: 既定の `model` はモデルだけを compile します。
  `model-loss` は同じモデルと policy/value loss をまとめて compile し、`--execution compile` と
  `--policy-rows prepared` が必須です。全行の policy が無い場合も policy head の勾配を `None` に保ちます。
  GradScaler・backward の呼出しは計測区間の Python 側に残ります。元モデルの parameter と
  保存形式は共通です。batch 数・合法手幅・policy 対象行数の変化で再 compile が起きる場合、その費用も
  発生した区間の時間に含まれます。
  CUDA Graph モードでは shape ごとに記録と memory pool が増えるため、warmup は window の全 batch が
  一巡する回数以上にし、再 compile／graph 記録が計測区間に入っていないかを profiler 等で確認してください。
- `--precision fp32|tf32|fp16|bf16`: `fp32` は TF32 無効、`tf32` は FP32 の行列演算で TF32 を許可、
  `fp16` / `bf16` は autocast を使います。FP16 は GradScaler を使い、overflow により省略された
  optimizer 更新数も出します。CUDA が無い場合や対応しない精度は失敗し、CPU へ切り替えません。
  CPU では `--device cpu --precision fp32` だけを使えます。
- `--policy-rows prepared|legacy`: 既定の `prepared` は CPU loader が作った policy 対象行の
  int64 index を使います。`legacy` は同じ batch の `policy_present` から loss 呼出し時に行を抽出し、
  CUDA 上での動的な行抽出に伴う同期を含む対照にします。入力 window の digest は元の 6 Tensor で
  計算し、この補助 index の有無では変わりません。
- `--fused-optimizer`: CUDA の fused AdamW を選びます。既定は無効。学習率と weight decay は
  `--learning-rate` (既定 0.001)、`--weight-decay` (既定 0) で固定できます。
- `--foreach-optimizer`: foreach AdamW を明示的に選びます。既定は無効で、従来の方式を保ちます。
  `--fused-optimizer` との併用はできません。
  既定は `fused=False` / `foreach=None` を渡し、対応する Torch 2.14 ではパラメータごとの方式になります。
  `optimizer_foreach_setting` は constructor の param group 設定 (`true` または `null`) を記録します。
- `--optimizer-execution eager|compile`: 既定は `eager`。`compile` は同じ AdamW の `step` を
  Inductor で compile します。モデル側の execution / compile mode とは独立し、optimizer の
  CUDA Graphs は無効です。単一 graph は要求せず、graph break を含み得ます。compile 失敗や
  再 compile 上限、parameter 更新を含む graph が無い場合は error にします。
  fused optimizer は tracing 対象外となるため、`--fused-optimizer` との併用は拒否します。
  `optimizer_compile_evidence` は optimizer 専用 backend が compile した graph 数と更新 graph 数で、
  forward の graph を含みません。呼出し回数や全更新の compile を保証する指標ではありません。
  `zero_grad(set_to_none=True)`・policy 教師なしの head の勾配復元・GradScaler は Python 側に残ります。
- `--optimizer-capturable`: 既定は無効で、CUDA のみ指定できます。CUDA で optimizer を compile
  するときは必須です。初回 trace による AdamW 設定の暗黙変更を避けるため、constructor へ明示します。
  比較時は eager にも同じ flag を渡し、foreach・学習率・weight decay・入力順序も揃えてください。
  fused eager との比較は実行方式全体の比較として扱い、compile 単独の効果と区別してください。
  JSON の `optimizer_capturable_resolved` は実際の param group 設定を示します。
  optimizer の初回 compile・状態初期化・policy 有無による再 compile の費用も、発生した区間に含みます。
  これらは benchmark 専用の指定で、trainer と再開 checkpoint の設定は変更しません。
- `--input-mode resident|stream`: 先頭最大 `--window-batches` 個の完全な batch を繰り返します。
  `resident` は計測前に device へ転送し、`stream` は同じ局面列を JSONL から再読込・転送します。
  データ全量は保持せず、resident も最大 32 batch に制限します。batch 未満の末尾は使いません。
  fixture 全体が 1 batch に満たなければ失敗します。

全行が `policy=null` の batch では、compile の有無にかかわらず policy head の重み・momentum・
更新回数を維持します。policy 教師がある場合は loss が 0 でも通常どおり更新し、weight decay も適用します。
教師の有無は転送前の CPU metadata で判定し、このための GPU 同期は増やしません。

同期した wall time と `cuda_stream_seconds` を別々に出します。CUDA event の時間にも CPU からの
演算投入待ちが入り得るため、純粋な kernel 時間ではありません。CUDA の peak allocated / reserved
メモリは warmup 後に計測し直します。各 step の loss・全 parameter の有限性・初期/最終重みの digest
は計測区間の外で検査します。現在の loss の `nonzero` は CUDA で同期を伴います。入力 fixture は
実行中に変更しないでください。FP16 は試行した sample 数と実際に optimizer が更新した sample 数の
両方で throughput を出します。

比較時は model config、seed、入力 window の digest、batch、warmup、steps、optimizer 条件を揃え、
一度に 1 つの設定だけを変えてください。各実行は同じ seed の初期重みから始めます。共有 CPU の負荷は
wall time と CUDA event の両方に影響し得るため、CUDA event だけを根拠に最速と判定しないでください。

## export

```bash
python -m rshogi_dl.export \
  --checkpoint "$SHOGI_DATA/runs/rshogi-dl/<run>/checkpoint.pt" \
  --output "$SHOGI_DATA/dl/transformer-v1-validation/<name>.onnx"
```

opset 18、batch 軸だけが動的な ONNX を書きます。書く前に次を検査し、合わなければ file を作りません。

| 名前 | 型 | shape |
| --- | --- | --- |
| 入力 `tokens` | int64 (u8) | `[B, 96]` (`[B, W]`) |
| 出力 `output_policy` | float32 | `[B, 2187]` (logit) |
| 出力 `output_value` | float32 | `[B, 1]` (sigmoid 後) |

- 利き・局面全体の特徴を持つモデルの入力は、engine と同じ u8 の行 `[token 96][局面全体 6][マス 81 × 33]`
  (無効な群は省く) です。`rshogi.input_format` は `stm-tokens-v2-attacks`・`stm-tokens-v2-position`・
  `stm-tokens-v2-attacks-position` のどれかになります。
- Conv は既定で 0 個。`ffn_depthwise_conv_kernel` では層ごとに 1 個、`input_conv_kernel` では 1 個増える。
  `residual_conv_blocks` が正なら Conv はブロック数の 2 倍に入口の 1 個を加えた数で、BatchNormalization は残らない
- attention を使う場合は MatMul / Softmax として graph に残っている
- export 時と違う batch (1 と 3) で実行でき、出力の shape と値域が正しい
- metadata が次のとおり

| key | 値 |
| --- | --- |
| `rshogi.input_format` | `stm-tokens-v1` (追加の特徴を持つモデルは上記の名前) |
| `rshogi.policy_format` | `direction-destination-2187-v1` |
| `rshogi.value_format` | `stm-expected-score-sigmoid-v1` |
| `rshogi.architecture` | `square-transformer-v1` (参考情報) |
| `rshogi.model_config` | モデル構成の JSON (参考情報) |
| `rshogi.training_status` | `validation-only` |

`rescore_psv` で評価値を付け直すときは、上のコマンドに `--value-only` を追加できます。
方策の計算を省き、出力は `output_value` だけになります。metadata には
`rshogi.value_only=true` を記録し、`rshogi.policy_format` は付けません。
DL USI エンジンや `--expand-output-dir` には両方の出力が必要です。

- 最後の token から値を読むときは、最終層の Q、attention の出力、FFN、残差とその後の正規化を
  その 1 行に絞ります。K・V とその入力の正規化、smolgen の符号生成までは全 token を使います。
  smolgen の最終射影は共有の有無にかかわらず、最後の query に対応する重みだけを使います。
- 連結 QKV、RoPE、`qk_norm`、相対位置・移動方向の bias、gate、post-norm、SwiGLU、
  RMSNorm、`hl_gauss`、持駒の集約、入力畳み込みにも対応します。最終層が FFN だけなら FFN を 1 行に絞ります。
- `value_mean_readout`、`value_square_channels`、`residual_conv_blocks`、
  `ffn_depthwise_conv_kernel`、`loop_steps`、`nested_blocks` のいずれかが有効なら
  encoder の全行を計算し、方策だけを省きます。

ONNX Runtime で使う場合は `--ort-fusion` で残差加算・正規化や BiasGELU の融合を適用できます。
`--value-only` と `qk_norm` を併用するときは、Q・K の正規化を誤って融合しないよう、LayerNorm を検出する処理を無効にします。
この出力は ONNX Runtime の拡張演算を使います。推論速度はモデル、batch 幅、実行環境に応じて確認してください。

## 出力の照合

```bash
python -m rshogi_dl.parity \
  --checkpoint "$SHOGI_DATA/runs/rshogi-dl/<run>/checkpoint.pt" \
  --onnx "$SHOGI_DATA/dl/transformer-v1-validation/<name>.onnx" \
  --data fixture.jsonl --provider cpu
```

fixture の先頭 4 行を使い、PyTorch (CPU) と ONNX Runtime の出力を batch 1 / 2 / 4、行の並べ替え、
同一行の反復で比べます。許容差は固定で、CPU は rtol 1e-4 / atol 1e-5、CUDA は rtol 1e-3 / atol 1e-4。
CUDA の照合では `use_tf32=0` を明示し、FP32 演算を使います。engine の `CudaTF32=true` は runtime の既定設定を保ち、この固定許容差の照合対象には含めません。指定した provider で実行できなかった場合は別の provider に切り替えず失敗します。成功すると、case
ごとの最大絶対差と provider の設定を JSON で出力します。

## テスト

```bash
cd python/rshogi-dl
pip install -r requirements-test.txt
export SHOGI_DATA=/path/to/shogi-data
python -m unittest discover -s tests -t . -v
```

- `SHOGI_DATA` は必須です。テストは `$SHOGI_DATA/runs/rshogi-dl/` と
  `$SHOGI_DATA/dl/transformer-v1-validation/` の下に一時 directory を作り、終了時に消します。
- Rust との突き合わせは、対応する binary を環境変数で渡したときに実行します。

| 環境変数 | 内容 |
| --- | --- |
| `RSHOGI_ENCODE_BIN` | 標準入力の SFEN を token と合法手 label に変換する binary (`crates/rshogi-dl` の example `encode`) |
| `RSHOGI_MODEL_PROBE_BIN` | ONNX を engine の推論経路で実行する binary (同 example `model_probe`)。ONNX Runtime の動的 library の指定は engine 側の設定に従う |
| `RSHOGI_RESCORE_BIN` | `dlshogi-onnx` を有効にした `rescore_psv`。指定時に token 形式の両出力・値だけのモデルを CPU で比較 |
| `RSHOGI_LEGACY_PROBE_BIN` | basic 専用の推論 example `evaluate`。旧 API の受理・拒否も検証する |
| `RSHOGI_PSV_ENCODER_BIN` | `psv_to_dl_rows` の CPU 方策出力を Python で読み、HCPE3 の公開まで検証する |
| `RSHOGI_DL_REQUIRE_INTEGRATION` | `1` にすると、必要な binary や cshogi が無いときに skip せず失敗させる (CI 用) |

```bash
cargo build --release -p rshogi-dl --features onnx --example encode --example model_probe --example evaluate
cargo build --release -p tools --no-default-features --features dlshogi-onnx --bin psv_to_dl_rows
export RSHOGI_ENCODE_BIN=$PWD/target/release/examples/encode
export RSHOGI_MODEL_PROBE_BIN=$PWD/target/release/examples/model_probe
export RSHOGI_LEGACY_PROBE_BIN=$PWD/target/release/examples/evaluate
export RSHOGI_PSV_ENCODER_BIN=$PWD/target/release/psv_to_dl_rows
```

fixture を自分で作るときも `encode` の出力 (`tokens` と `labels` の label) を使ってください。

package の追加依存 `cpu` / `cuda` はそれぞれ `onnxruntime` / `onnxruntime-gpu` を選びます。同じ環境に両方をインストールしないでください。`requirements.txt` は CPU 用です。


### 学習時の反転とモデルの選択肢

以下はすべて既定で無効です。反転は trainer の引数、ほかは `--model-config` の JSON に追加する設定です。

- `--mirror-augmentation` は学習行ごとに確率 1/2 で盤の筋、合法手のラベル、相手の着手ラベルを左右反転します。持駒の数と手番は変えません。検証行には適用しません。
- `"hl_gauss": true` は勝率を 81 等分し、標準偏差 0.75 区間の正規分布を区間ごとに積分・正規化した教師で交差エントロピーを最小化します。検証では区間中央の期待値で従来と同じ BCE を計算し、ONNX はその期待値を返します。
- `"move_geometry_bias": true` は桂の跳び、角筋、飛筋、香の前後、玉の隣接、持駒を打てる段について、層とヘッドごとに重なる項の重みを加算します。残差畳み込みでは持駒の token が幹に入らないため、持駒を打てる段の項は使いません。遮蔽は含みません。`relative_position_bias` と排他です。
- `"layers": 8, "loop_steps": 5` は最初の 2 層の後、反復ごとの埋め込みを加えて中央の 4 層を 5 回使います。各回に共通の後段 2 層を通し、各出口の損失の平均を取ります。反復回数は 1〜5 です。検証と配備には最終出口を使います。同じ重みで短い反復を調べるには `python -m rshogi_dl.export` に `--loop-steps 2` などを足します。学習時より多い回数は指定できません。

モデルの 3 設定ではブロック単位のコンパイル・融合実行とモデル拡張は使えません。まず eager で使ってください。ヒストグラムと反復モデルは主方策・価値のみで学習し、補助 head との併用には対応していません。
