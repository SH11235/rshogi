# pack_tools — 学習用 PSV の検査・変換・加工ツールを選ぶ

NNUE 学習用の PackedSfenValue（PSV）を検査し、評価値を付けて学習用に並べ替える手順を紹介します。既存の教師に新しい局面を足すときは [教師データの追加](training_data_pipeline.md) を参照してください。

## クイックスタート

評価値が付いた PSV を検査し、正常な行をシャッフルする例です。

```bash
cargo run --release -p tools --bin validate_psv -- \
  --data data.psv --output clean.psv
cargo run --release -p tools --bin shuffle_psv -- \
  --input clean.psv --output shuffled.psv --seed 42
```

- 検査結果と正常な行の件数を確かめてから次へ進みます。数 GB 以上のファイルでは、[shuffle_psv](shuffle_psv.md) の `--chunk-size` でメモリに収まる件数を指定します。
- [対局ごとの終局の集計](psv_profile.md) は、棋譜順が残っているうちに済ませます。重複を除くときも、どの行を残すかが入力順で決まるので、シャッフルの前に行います。
- 目的に応じて、[分割](#split_psv)・[結合](#merge_psv)・[再評価](#rescore_psv)・[静止探索による置換](#preprocess_psv)・[対局ログの変換](#jsonl_to_psv)・[方策による局面の追加](#expand_psv_from_policy) を選んでください。

## PackedSfenValue 形式

やねうら王の PackedSfenValue と互換で、1 レコードは 40 バイトです。

| フィールド | バイト数 | 説明 |
|------------|--------|------|
| sfen | 32 | PackedSfen（局面） |
| score | 2 | 評価値（i16） |
| move | 2 | Move16 形式。gensfen が直接出力する PSV では最善手ラベル、`pack_to_psv` で pack から展開した PSV では実着手ラベル |
| game_ply | 2 | 手数（u16） |
| game_result | 1 | 勝敗（1=勝ち, 0=引分, -1=負け） |
| padding | 1 | 探索木の標本を示すビットなど |

## 重複除去ツールの選び方

どの方式も先頭 32 バイトの PackedSfen で判定し、最初に出現した行を優先します。数十億件未満でメモリに収まるなら `psv_dedup` が手軽です。読み書きの時間を抑えたい場合は、一時ファイルの書き出しと読み戻しが不要な 1 パスの方式を優先します。数十 GiB 以上のメモリを使えて、偽陽性を許容できるなら 1 パスのブルームフィルタが向きます。完全一致が必要なときやメモリを抑えたいときは、一時ディスクを用意して分割します。

| ツール | 方式 | 正確性 | メモリ | 一時ディスク | I/O パス | 想定規模 |
|---|---|---|---|---|---|---|
| [`psv_dedup`](psv_dedup.md) | 全件 `HashSet<u64>` | ほぼ完全一致 (64bit hash 衝突のみ) | ユニーク局面数 × ~16 B | 不要 | 1 | 数億〜数十億 |
| [`psv_dedup_bloom`](psv_dedup_bloom.md) | Blocked Bloom Filter | 近似 (`--fpr` で制御、偽陽性あり) | 固定 (入力規模と `fpr` で決定) | 不要 | 1 | 数百億 (メモリ潤沢) |
| [`psv_dedup_partition`](psv_dedup_partition.md) | ディスクパーティション + `HashSet<[u8;32]>` | **完全一致** | 最大パーティションのユニーク局面ぶん | 入力と同等 | 2 | 数十億〜数百億 (メモリ限定) |

既存の教師を `--reference` で指定して差分を抽出できるのは、[psv_dedup_bloom](psv_dedup_bloom.md) と [psv_dedup_partition](psv_dedup_partition.md) です。各方式の全オプションと再開条件はリンク先を参照してください。

### psv_dedup_check

事前に [重複率を調べる](psv_dedup_check.md) ときに使います。既定では 64 ビットのハッシュ値ごとに出現回数を `HashMap` に記録し、重複度の分布も表示します。同じハッシュ値の出現回数を正確に集計できるのは 4,294,967,295 件（`u32` の上限）までです。異なるハッシュ値が増えるほどメモリを使います。ハッシュの衝突は区別できません。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--data` | — | 入力（ファイル・ディレクトリ・glob、カンマ区切り可）。`--input-dir` とどちらか一方が必須 |
| `--input-dir` | — | 入力ディレクトリ |
| `--pattern` | `*.bin` | ディレクトリで探すファイル名 |
| `--max-positions` | `0` | 入力件数の上限（0 は全件） |
| `--by-ply` | off | 手数別にも集計し、手数の昇順で先頭 50 種類まで表示する |
| `--table-size` | — | 固定メモリの近似集計に使う直接マップ表の要素数。2 のべき乗に切り上げる。`4G` なら表は 32 GiB |

### psv_dedup

[psv_dedup](psv_dedup.md) は入力をパス順に読み、既出のハッシュ値を持つ行を除きます。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input` | — | 入力（ファイル・ディレクトリ・glob、カンマ区切り可）。`--input-dir` とどちらか一方が必須 |
| `--input-dir` | — | 入力ディレクトリ |
| `--pattern` | `*.psv` | ディレクトリで探すファイル名 |
| `--output` | 必須 | 重複を除いた PSV |
| `--max-positions` | `0` | 入力件数の上限（0 は全件） |

## ほかのプログラムから呼ぶ

次の 4 つのオプションは、このページで紹介するツールのうち `psv_dedup`・`validate_psv`・`split_psv`・`merge_psv`・`shuffle_psv`・`preprocess_psv`・`rescore_psv`・`psv_profile`・`gensfen` で共通です。詳しくは [ジョブの入出力](job-interface.md) を参照してください。

| オプション | デフォルト | 説明 |
|---|---|---|
| `--describe-json` | off | 引数と入出力の仕様を JSON で表示する。単独で指定する |
| `--validate-only` | off | 処理を始めずに実行条件を検査する |
| `--job-status-file PATH` | — | 進みと終了状態を書くファイル |
| `--job-stop-file PATH` | — | 停止要求を受け取るファイル |

## PSV を検査して並べ替える

### validate_psv

不正な局面を検出し、`--output` を指定したときだけ正常な行を別ファイルに書き出します。

```bash
# 検出のみ
cargo run -p tools --release --bin validate_psv -- \
  --data data.psv

# ディレクトリ内の全ファイルをチェック
cargo run -p tools --release --bin validate_psv -- \
  --input-dir /path/to/dir --pattern "*.bin"

# 不正レコードを除去して出力
cargo run -p tools --release --bin validate_psv -- \
  --data data.psv --output clean.psv
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `--data` | — | 入力（ファイル・ディレクトリ・glob、カンマ区切り可）。`--input-dir` とどちらか一方が必須 |
| `--input-dir` | — | 入力ディレクトリ |
| `--pattern` | `*.bin` | ディレクトリで探すファイル名 |
| `--output` | — | 正常な行を保存する PSV |
| `--max-errors` | `100` | 不正な行の詳細を表示する件数 |
| `-t`、`--threads` | `0` | スレッド数（0 は自動） |

[validate_psv](validate_psv.md) は PackedSfen を展開できない行（ハフマン符号の破損など）、SFEN の解析エラー、玉の不在、駒数超過、行き所の無い駒、二歩、手番でない側の玉への王手、勝敗が -1・0・1 以外の行を調べます。ファイルサイズが 40 バイトの倍数でない場合は末尾の端数も報告します。

### shuffle_psv

学習時に入力順による偏りを防ぐには、全件のシャッフルが必要です。[中断後の復元方法](shuffle_psv.md) を確認してから削除オプションを使ってください。

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `-o`、`--output PATH` | 必須 | 並べ替えた PSV の保存先 |
| `--seed N` | — | 乱数シード（u64）。省くとランダムに決める |
| `--chunk-size N` | `0` | 1 チャンクのレコード数の目安。0 または入力件数以上なら全件をメモリに読む |
| `--force` | off | 利用可能メモリが足りないときや取得できないときも続行する |
| `--delete-chunk-files` | off | チャンク方式の Pass 2 で出力済みの一時ファイルを順次削除する |
| `--delete-input-after-pass1` | off | チャンク方式の Pass 1 が成功したら元の入力を削除する |

### split_psv

[split_psv](split_psv.md) は指定した件数か容量で分割します。少しずつ読み書きするので、大きなファイルでも使えます。

```bash
# 1 ファイル 1 億局面で分割
cargo run -p tools --release --bin split_psv -- \
  --input data.psv --output-prefix split/train \
  --records-per-file 100000000

# 1 ファイル 4GB 目安で分割
cargo run -p tools --release --bin split_psv -- \
  --input data.psv --output-prefix split/train \
  --bytes-per-file 4GB
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input` | 必須 | 入力 PSV |
| `--output-prefix` | 必須 | 出力名の先頭部分（例は `split/train_000.bin` から） |
| `--records-per-file` | — | 1 ファイルの局面数（1 以上）。`--bytes-per-file` とどちらか一方が必須 |
| `--bytes-per-file` | — | 1 ファイルの容量（40 バイト以上）。`4GB`・`3500MiB` など |
| `--write-chunk-records` | `1000000` | 一度に読み書きする局面数（1〜13,421,772、上限 512 MiB） |
| `--start-index` | `0` | 最初のファイル番号 |
| `--digits` | `3` | ファイル番号の最小桁数（0 は 1 として扱う） |
| `--suffix` | `.bin` | 出力ファイルの拡張子 |

### merge_psv

複数の PSV を 1 ファイルに結合します。`--input` では列挙順、`--input-dir` ではファイル名順です。接頭辞と拡張子が同じなら末尾の数字は数値順になり、`train_2.bin` が `train_10.bin` より先です。同名ならパス順です。

```bash
# 明示した順序で結合
cargo run -p tools --release --bin merge_psv -- \
  --input split/train_000.bin,split/train_001.bin,split/train_002.bin \
  --output merged.psv

# ディレクトリから結合
cargo run -p tools --release --bin merge_psv -- \
  --input-dir split --pattern "train_*.bin" \
  --output merged.psv
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input` | — | 入力ファイル（カンマ区切り）。`--input-dir` とどちらか一方が必須 |
| `--input-dir` | — | 入力ディレクトリ |
| `--pattern` | `*.bin` | `--input-dir` でファイル名に適用する glob |
| `--recursive` | off | `--input-dir` の下のサブディレクトリも探す |
| `-o`、`--output` | 必須 | 結合した PSV |
| `--write-chunk-records` | `1000000` | 一度に読み書きする局面数（1〜13,421,772、上限 512 MiB） |

## 評価値や局面を変える

### rescore_psv

評価値が無い教師や、別のモデルで評価し直したい教師に使います。出力先はディレクトリで、入力と同じファイル名で保存します。次の例では `rescored/data.psv` ができます。

```bash
cargo run --release -p tools --bin rescore_psv -- \
  --input data.psv --output-dir rescored \
  --nnue "$SHOGI_DATA/nnue/model.nnue" --use-qsearch --threads 8
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input` | 必須 | 入力 PSV（複数可、glob 可） |
| `-o`、`--output-dir` | 必須 | 再評価したファイルの保存先 |
| `--out-scores` | off | 評価値だけを `<入力名>.scores.i16` に出力。`--dlshogi-onnx-model`（基本 plane・token の直接推論）と `--nnue`（静的評価）のどちらか一方だけを指定する。件数制限・入力削除・王手除外・探索・置換・展開と併用不可 |
| `-t`、`--threads` | `0` | 内蔵 NNUE の評価・探索と `--dlshogi-onnx-model`（基本 plane・token）の CPU 側の特徴量作成に使うスレッド数（0 は自動）。拡張 plane と外部 USI エンジンには適用しない |
| `--limit` | `0` | 各入力の件数上限（0 は無制限） |
| `--score-clip` | `10000` | 評価値を ±指定値に収める。0〜32767 を指定する。負の値では上下限が逆転して処理に失敗する |
| `--skip-in-check` | off | 再評価の出力から王手局面を除く。方策展開には適用しない。親・子にはそれぞれ `--expand-skip-parent-in-check`・`--expand-skip-child-in-check` を使う |
| `-v`、`--verbose` | off | 内蔵 NNUE の評価・探索と外部エンジンのエラー詳細を表示する。ONNX の直接推論には適用しない |
| `--delete-input` | off | 今回処理を完了し、主出力が空でない場合だけ入力ファイル全体を削除する。完成済みとしてスキップした入力は残す |

通常の PSV 出力では、モデルを変更しても既存の出力サイズだけで完成済みと判定する場合があります。別のモデルで再評価するときは、新しい `--output-dir` を指定してください。

TensorRT のキャッシュは重みの違いを検出できません。古いモデルでの推論を避けるため、`--onnx-tensorrt-cache` はモデルごとに分け、重みを差し替えたときも新しいディレクトリを指定してください。詳しくは[キャッシュの更新](rescore_psv.md#キャッシュの更新)を参照してください。

**試走では `--limit` と `--delete-input` を併用しないでください。** 一部のレコードだけを処理しても、出力が空でなければ未処理分を含む元ファイル全体が削除されます。

#### 内蔵 NNUE と外部エンジン

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue` | — | 内蔵 NNUE のモデル。外部エンジンも ONNX も使わないときは必須 |
| `--fv-scale` | `0` | 内蔵 NNUE の倍率設定。0 は自動、負の値は不可。正の値は内蔵 NNUE 使用時のみ指定可。ONNX 併用時は `--qsearch-leaf-label` が必要。`--engine` と排他 |
| `--source-fv-scale` | `24` | 出力換算前の FV_SCALE |
| `--target-fv-scale` | `24` | 出力換算後の FV_SCALE。正の整数を指定する。0 は内蔵 NNUE の換算時にゼロ除算になる。24 から 16 にすると 1.5 倍 |
| `--ls-bucket-mode` | — | ヘッダに `ls_bucket=` の無い LayerStacks で必須。`progresskpabs`・`progresskpabsq16`・`kingrank9` |
| `--ls-progress-buckets` | — | 進行度方式で必須。1 以上、格納数以下 |
| `--ls-progress-coeff` | — | 進行度係数。進行度方式で bucket 数が 1 以外なら必須 |
| `--allow-routing-buckets-mismatch` | off | 互換用。格納数を超える指定は不可 |
| `--use-qsearch` | off | 静止探索を使う。`--skip-in-check` で除外しなかった王手局面は静的評価する。`--search-depth`・外部エンジン・ONNX と排他 |
| `--search-depth` | — | 探索の深さを正の手数で指定する。0 以下では最大 246 手まで探索する。静止探索指定・外部エンジン・ONNX と排他 |
| `--emit-bestmove` | off | 探索の最善手を move16 に保存する。`--search-depth` が必要 |
| `--hash-mb` | `64` | 深さ指定時のスレッドごとの置換表の容量（MiB） |
| `--max-nodes` | `0` | 深さ指定時の局面ごとのノード上限（0 は無制限） |
| `--max-time` | `0` | 深さ指定時の局面ごとの時間上限（ミリ秒）。正の値で制限し、0 以下は無制限 |
| `--apply-qsearch-leaf` | off | 内蔵 NNUE で静止探索の末端に置換する。王手局面は置換しない。深さ指定時は無効 |
| `--max-ply` | `16` | 静止探索の最大の深さ |
| `--engine` | — | 外部 USI エンジン。実行ファイルと同じディレクトリに `engine_options.txt` があると起動できない。ONNX・静止探索指定・深さ指定と排他 |
| `--engine-nodes` | `1` | 外部エンジンに送るノード数（0 は `go depth 1`） |
| `--usi-option` | — | 外部エンジンの設定（`Name=Value`、複数可）。名前・値に独立した単語の `name`・`value` は使えない（大文字小文字を問わない）。資源指定では途中の空白を半角スペース 1 つにする。[出力パスの保護](rescore_psv.md#出力パスの保護)を参照 |
| `--engine-timeout` | `600` | 応答待ちの秒数を受け取るが、指定時間を過ぎても外部エンジンの応答待ちを打ち切らない |
| `--engine-threads` | `1` | 並列に起動する外部エンジンの数。CLI で 0 を指定すると 1 として扱う |

非 LayerStacks モデルや、ヘッダに `ls_bucket=` があるモデルでは振り分けの 3 引数を省きます。`kingrank9` は格納数が 9 の場合だけ使えます。`--ls-progress-buckets` と `--ls-progress-coeff` はどちらも併用できません。

FV_SCALE は nn.bin で 24、nnue-pytorch で 16 を使う例があります。形式だけで換算を決めず、モデルと学習器が想定する値を確認します。`--source-fv-scale` と `--target-fv-scale` による出力換算は内蔵 NNUE の評価・探索だけに適用します。外部エンジンと ONNX の出力には適用しません。

#### ONNX と方策の展開

| オプション | デフォルト | 説明 |
|---|---|---|
| `--onnx-model` | — | 拡張 plane のモデル。`aobazero-onnx` が必要。`--dlshogi-onnx-model` と排他 |
| `--dlshogi-onnx-model` | — | 基本 plane、`stm-tokens-v1`、`stm-tokens-v2-attacks`、`stm-tokens-v2-position`、`stm-tokens-v2-attacks-position` のモデル。既定で有効な `dlshogi-onnx` が必要 |
| `--onnx-batch-size` | `1024` | 一度に推論する局面数（1 以上）。0 では入力を読まずに終了することがある。バッチ次元が 1 固定の token モデルでは `--onnx-batch-size 1` が必須 |
| `--onnx-gpu-id` | `0` | 0 以上の GPU 番号をカンマ区切りで指定する。同じ番号を複数回指定できる。CPU は `-1` だけを指定する |
| `--onnx-sessions` | `2` | GPU 番号の指定 1 項目あたりのセッション数（1〜4）。`--onnx-gpu-id 0,0` なら GPU 0 に指定値の 2 倍のセッションを作る。CPU は常に 1 |
| `--onnx-tensorrt` | off | GPU で TensorRT FP16 を使う |
| `--onnx-tensorrt-cache` | — | TensorRT エンジンの保存先。モデルごとに専用のディレクトリを指定することを推奨 |
| `--onnx-draw-ply` | `0` | 拡張 plane の引き分け手数（0 は調整なし） |
| `--onnx-eval-scale` | `600.0` | 評価値への換算係数（正の有限値） |
| `--ort-profile` | — | 最初のセッションだけを計測し、指定値を結果の JSON ファイル名の接頭辞に使う。ジョブ定義と事前検証ではディレクトリとして扱う |
| `--expand-output-dir` | — | ONNX で展開した局面の保存先。`--output-dir` とは別にする |
| `--expand-threshold` | `10.0` | 展開時の閾値（%、0 より大きく 100 以下の有限値） |
| `--expand-skip-parent-in-check` | off | 展開時に王手されている親を除く |
| `--expand-skip-child-in-check` | off | 展開時に王手されている子を除く |
| `--expand-links` | off | 子ごとの親の行番号・手のラベル・確率を [対応表](rescore_psv.md#親と手の対応表--expand-links) に書く |
| `--qsearch-leaf-label` | off | 局面を保ち末端で評価する。`--nnue` と `--dlshogi-onnx-model` が必須。末端置換指定・方策展開と排他 |
| `--qsearch-leaf-replacement-output` | — | 末端に置換した教師も保存する別のディレクトリ。`--qsearch-leaf-label` が必要 |

モデルの準備・再開条件・GPU の設定は [rescore_psv](rescore_psv.md) を参照してください。

### preprocess_psv

静止探索の最善手順を進めた末端局面に置き換えます。王手局面を除くなら次の例に `--skip-in-check` を足します。

```bash
cargo run -p tools --release --bin preprocess_psv -- \
  --input data.psv --output processed.psv \
  --nnue model.nnue --rescore \
  --moved-mask moved.bits
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input PATH` | 必須 | 入力 PSV |
| `-o`、`--output PATH` | — | 変換後の全件を保存する PSV。省くなら `--moved-mask` が必須 |
| `--moved-mask PATH` | — | 局面が変わった行を示すビット列の保存先。各バイトの下位ビットから順に記録する（LSB-first） |
| `--moved-leaf PATH` | — | 変更行だけの末端 PSV。`--moved-leaf-index` と組で指定する |
| `--moved-leaf-index PATH` | — | 末端 PSV に対応する入力番号。`--moved-leaf` が必要 |
| `--max-ply N` | `16` | 静止探索の最大の深さ |
| `-t`、`--threads N` | `1` | 並列処理のスレッド数（0 は自動） |
| `--nnue PATH` | — | NNUE モデル。省くと駒得で評価する |
| `--fv-scale N` | `0` | 静止探索と再評価で使う FV_SCALE。0 は自動、正の値で上書きするには `--nnue` が必要。負の値は不可 |
| `--ls-bucket-mode MODE` | — | ヘッダに `ls_bucket=` が無い LayerStacks で必須。`progresskpabs`・`progresskpabsq16`・`kingrank9` |
| `--ls-progress-buckets N` | — | 進行度方式で必須。振り分ける bucket 数（1 以上、格納数以下） |
| `--ls-progress-coeff PATH` | — | 進行度方式の係数ファイル。bucket 数が 1 以外なら必須 |
| `--limit N` | `0` | 入力の先頭から処理する行数の上限（0 は全件） |
| `-v`、`--verbose` | off | 行ごとの処理エラーの詳細を表示する |
| `--no-fix-stm-sign` | off | 手番が変わっても元の score と game_result の符号を補正しない |
| `--rescore` | off | 末端を NNUE で再評価する。`--nnue` が必要 |
| `--skip-in-check` | off | 王手局面を除く。`--output` が必要 |
| `--score-clip N` | `10000` | `--rescore` の評価値を ±N に収める（0〜32767） |

非 LayerStacks モデルや、ヘッダに `ls_bucket=` があるモデルでは振り分けの 3 引数を省きます。`kingrank9` は格納数が 9 の場合だけ使えます。`--ls-progress-buckets` と `--ls-progress-coeff` はどちらも併用できません。

`--output` を省くとマスクは物理入力番号に対応します。末端 PSV と入力番号を対で保存する方法や第 2 評価値を持つ入力の注意点は [preprocess_psv](preprocess_psv.md) を参照してください。

#### 変更行だけを DL モデルで再評価して書き戻す

`psv_select_by_mask` と `psv_scatter_by_mask` を組み合わせる場合、マスクは `preprocess_psv` の出力 `leaf.psv` に対応します。原本の `shard.psv` には適用しないでください。抽出した PSV の行順は書き戻すまで変えないでください。

```bash
# 1. qsearch 葉置換と同時に変更行 mask を生成
cargo run --release -p tools --bin preprocess_psv -- \
  --input shard.psv --output leaf.psv --nnue qsearch.nnue \
  --moved-mask moved.bits

# 2. leaf.psv から変更行だけを入力順に抽出
cargo run --release -p tools --bin psv_select_by_mask -- \
  --input leaf.psv --mask moved.bits --out moved.psv

# 3. 抽出した PSV を DL モデルで再評価（出力は rescored/moved.psv）
cargo run --release -p tools --bin rescore_psv -- \
  --input moved.psv --output-dir rescored \
  --dlshogi-onnx-model model.onnx

# 4. 同じ mask で score を leaf.psv の対応行へ書き戻す
cargo run --release -p tools --bin psv_scatter_by_mask -- \
  --input leaf.psv --mask moved.bits \
  --compact rescored/moved.psv --out final.psv
```

マスクの検証条件と書き戻し時の packed SFEN 照合は
[`psv_select_by_mask`](psv_select_by_mask.md) と
[`psv_scatter_by_mask`](psv_scatter_by_mask.md) を参照してください。DL 推論のセットアップと
高速化オプションは [`rescore_psv`](rescore_psv.md) にあります。

### fix_scores

前処理済みの各行の score だけを、元の PSV の同じ行の値で上書きします。両ファイルは同じサイズで、40 バイトの倍数である必要があります。局面が異なっても書き換えるので、並びと手番の対応を確認してください。

次の例では比較だけを行います。確認後に `--yes` を足して実行すると `fixed.psv` ができます。

```bash
cargo run --release -p tools --bin fix_scores -- \
  --original data.psv --preprocessed processed.psv --output fixed.psv
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `--original` | 必須 | 評価値を取り出す元の PSV |
| `--preprocessed` | 必須 | 書き換え対象の前処理済み PSV |
| `-o`、`--output` | — | 出力 PSV。省略時は `--yes` を付けると前処理済みファイルを直接更新する |
| `--sample-count` | `5` | 比較のために表示する件数 |
| `--yes` | off | 実際に書き込む。省くと比較だけで終了する |
| `--progress-interval` | `1000000` | 進みを表示する間隔（件数） |

## JSONL と PSV の変換

### psv_to_jsonl

PSV の中身を 1 局面ずつ確認できます。出力は対局ログとは別の形式で、次の `jsonl_to_psv` で元に戻すことはできません。

```bash
cargo run -p tools --release --bin psv_to_jsonl -- \
  --input data.psv --output data.jsonl
```

出力の例です。

```json
{"sfen":"lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1","score":123,"depth":0,"best_move":"7g7f","nodes":0}
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input` | 必須 | 入力 PSV |
| `-o`、`--output` | 必須 | 出力 JSONL |
| `--limit` | `0` | 読む件数の上限（0 は全件） |
| `-v`、`--verbose` | off | 変換できずに飛ばした行の詳細を警告ログに出す。表示には `RUST_LOG=warn` も設定する |

`depth` と `nodes` は常に 0 です。`best_move` は記録された手を USI 表記にしたものです。

### jsonl_to_psv

`tournament` が出力し `analyze_selfplay` で集計できる自己対局ログから、`move` 行の `sfen_before` と `move_usi`、`result` 行の勝敗を組み合わせて PSV を作ります。`eval.score_cp` は ±10000 に収め、無ければ `eval.score_mate` の符号に応じて 10000・0・-10000 を使います。別のエンジンの評価値にするには、後で [再評価](#rescore_psv) します。

```bash
cargo run -p tools --release --bin jsonl_to_psv -- \
  --input-dir runs/selfplay \
  --pattern "*.jsonl" \
  --output selfplay_from_jsonl.psv \
  --missing-score zero
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `--input` | — | 入力 JSONL（ファイル・ディレクトリ・glob、カンマ区切り可）。`--input-dir` とどちらか一方が必須 |
| `--input-dir` | — | 入力ディレクトリ |
| `--pattern` | `*.jsonl` | ディレクトリで探すファイル名 |
| `-o`、`--output` | 必須 | 出力 PSV |
| `--missing-score` | `skip` | 評価値が無い局面を除く（`skip`）か 0 にする（`zero`） |
| `--max-games` | `0` | 書き出す対局数の上限（0 は全件） |

#### 未決の対局と破損ログ

変換後は必ず Summary の件数を確認してください。プロセスが落ちてログが途中で切れたり、一部が NUL で埋まったりしても、読める行から変換を続けます。

| 表示 | 除いたもの |
|---|---|
| `Skipped in-progress` | `in_progress`・`interrupted`・`censored` の未決局。古い CSA の `draw` も理由が `interrupted`・`censored` なら除く。`max_moves` の引き分けは残す |
| `Skipped error games` | エラーが記録された対局 |
| `Truncated tail lines` | 改行が無く、先頭の空白を除いて `{` で始まる不完全な JSON の最終行。そこでそのファイルを読み終える |
| `Corrupt lines` | 不正な UTF-8 や上記以外の壊れた JSON。ファイルごとに先頭 5 件まで警告する |
| `Parse errors` | JSON として読めても必須欄の欠落や型の違いなどで解釈できない行。未知の `type` は無視する |
| `Orphan games` | `result` を失い勝敗が分からない対局。局面もまとめて捨てる |

## 方策から次の局面を作る

### expand_psv_from_policy

ONNX の方策が閾値を超える確率を付けた合法手を 1 手進め、新しい局面を PSV に保存します。評価と展開に同じモデルを使うなら、[両方を一度に実行](#同じモデルで再評価と展開を行う) できます。

先に [ONNX Runtime を用意](rescore_psv.md) し、入力・モデル・ランタイムのライブラリとは別のファイルに出力します。[出力パスの保護](expand_psv_from_policy.md#出力パスの保護) も参照してください。

```bash
# 拡張 plane 形式を有効にしてビルド
cargo build --release -p tools --features aobazero-onnx --bin expand_psv_from_policy

# 拡張 plane 形式のモデルで実行
ORT_DYLIB_PATH=/path/to/onnxruntime-linux-x64-gpu-1.24.2/lib/libonnxruntime.so \
cargo run --release -p tools --features aobazero-onnx --bin expand_psv_from_policy -- \
  --input data.psv --output expanded.psv \
  --onnx-model aoba_model.onnx

# 基本 plane 形式のモデルで実行
ORT_DYLIB_PATH=/path/to/onnxruntime-linux-x64-gpu-1.24.2/lib/libonnxruntime.so \
cargo run --release -p tools --bin expand_psv_from_policy -- \
  --input data.psv --output expanded.psv \
  --dlshogi-onnx-model policy_model.onnx
```

| オプション | デフォルト | 説明 |
|---|---|---|
| `-i`、`--input` | 必須 | 入力 PSV |
| `-o`、`--output` | 必須 | 出力 PSV |
| `--onnx-model` | — | 拡張 plane（AobaZero）。`--dlshogi-onnx-model` とどちらか一方が必須。`aobazero-onnx` が必要 |
| `--dlshogi-onnx-model` | — | dlshogi 配布モデルと互換の基本 plane または `stm-tokens-v1`。既定で有効な `dlshogi-onnx` が必要 |
| `--draw-ply` | `0` | 拡張 plane の引き分け手数 |
| `--batch-size` | `1024` | 一度に推論する局面数（1 以上）。バッチ次元が 1 固定の token モデルでは `--batch-size 1` が必須 |
| `--gpu-id` | `0` | GPU 番号。CPU は `--gpu-id=-1` |
| `--tensorrt` | off | plane 形式の GPU 推論に TensorRT FP16 を使う。token 形式では不可 |
| `--tensorrt-cache` | — | TensorRT エンジンの保存先 |
| `--threshold` | `10.0` | 選択確率の閾値（%）。ちょうど同じ確率の手は含めない |

出力は手数を 1 増やし（上限 65535）、親の探索木標本マーカーを引き継ぎます。`score`・`move16`・`game_result` は 0 です。必要に応じて評価値を付け直してください。進捗バーに局面数・処理速度・経過時間を表示します。Ctrl-C では読み込んだバッチまで処理し、そこまでの出力を残します。

#### バッチサイズの目安

DL水匠15b（55 MB）と RTX 3080 Ti、CUDA EP で 50 万局面を閾値 10% で展開した例です。GPU 推論に時間がかかるこの条件では 1024〜2048 を推奨します。

| バッチサイズ | 処理時間 | スループット | 展開率 |
|:---:|:---:|:---:|:---:|
| 256 | 66s | ~7,600 局面/s | 2.17x |
| 1024 | 63s | ~8,000 局面/s | 2.17x |
| 2048 | 58s | ~8,600 局面/s | 2.17x |

## 教師を作ってから学習に渡すまで

### gensfen で生成する

[gensfen](gensfen.md) は探索の評価値を記録するので、そのまま使うなら再評価は不要です。

```bash
cargo run --release -p tools --bin gensfen -- \
  --eval-file "$SHOGI_DATA/nnue/model.bin" --games 1000 --nodes 80000 \
  --out-dir "$SHOGI_DATA/teachers/myrun"
cargo run --release -p tools --bin shuffle_psv -- \
  --input "$SHOGI_DATA/teachers/myrun/gensfen.psv" --output training_shuffled.psv
```

`--out-dir` を省略すると `runs/gensfen/<timestamp>/gensfen.psv` に保存します。`--out-dir` を変えてもファイル名は `gensfen.psv` です。複数回の出力を集めるときは `data/*/gensfen.psv` のように親に合わせて探し、[結合](#merge_psv) してからシャッフルします。

### 既存の棋譜から生成する

`floodgate_pipeline` などで抽出した SFEN を PSV に変換した場合など、評価値が無いときは、[再評価の例](#rescore_psv) の後に `--input rescored/data.psv` でシャッフルします。静止探索の末端に置き換えて学習させたいときは [preprocess_psv](#preprocess_psv) の例を使います。

### 同じモデルで再評価と展開を行う

`rescore_psv` の `--expand-output-dir` で、1 回の GPU 推論から value 出力で再評価し、policy 出力で次の局面を作ります。入出力も減らせるため、同じモデルを使う場合に推奨します。

```bash
# 1 パス版: rescore + expand を同一推論で同時に実行
cargo run --release -p tools --bin rescore_psv -- \
  --input data.psv --output-dir rescored/ \
  --expand-output-dir expanded/ \
  --expand-threshold 10.0 \
  --dlshogi-onnx-model model.onnx \
  --onnx-tensorrt --onnx-tensorrt-cache "$SHOGI_DATA/teachers/trt_cache/model"

# expanded/data.psv は score=0 で書き出されるため、NNUE で再スコア
cargo run -p tools --release --bin rescore_psv -- \
  --input expanded/data.psv --output-dir rescored_expanded/ \
  --nnue model.nnue --use-qsearch

# 元データと結合してシャッフル
cat rescored/data.psv rescored_expanded/data.psv > combined.psv
cargo run -p tools --release --bin shuffle_psv -- \
  --input combined.psv --output training_shuffled.psv
```

### 展開だけを別のモデルで行う

評価済みの教師に次の局面だけを追加するときや、再評価と展開に異なるモデルを使うときは次のように実行します。

```bash
# 1. ポリシーで局面拡張（確率 10% 超の手の次局面を生成）
cargo run --release -p tools --bin expand_psv_from_policy -- \
  --input data.psv --output expanded.psv \
  --dlshogi-onnx-model policy_model.onnx --threshold 10.0

# 2. 拡張局面にスコアを付与（rescore 用モデル）
cargo run -p tools --release --bin rescore_psv -- \
  --input expanded.psv --output-dir rescored/ \
  --nnue model.nnue --use-qsearch

# 3. 元データと結合してシャッフル
cat data.psv rescored/expanded.psv > combined.psv
cargo run -p tools --release --bin shuffle_psv -- \
  --input combined.psv --output training_shuffled.psv
```
