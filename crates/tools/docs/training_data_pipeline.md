# training_data_pipeline — 既存の教師データに新しい局面を追加する

重複を除いてシャッフルした既存の教師に、新しい教師の差分だけを足し、全体を混ぜ直します。どちらも 1 レコード 40 バイトの PackedSfenValue（PSV）を使います。

## クイックスタート

リポジトリのルートから Bash で実行します。`$SHOGI_DATA/teachers` に既存の `existing_deduped_shuffled.bin` と新しい `new_data.bin` を置き、出力には未使用の名前を選んでください。

`new_data.bin` が空なら、追加作業は不要です。`psv_dedup_bloom` は差分ファイルを作らず、`Output records` も表示せずに正常終了します。入力が 1 件以上あり、全件を重複と判定した場合は、空の差分ファイルを作り、`Output records` に 0 を表示します。

```bash
(
  set -e
  data="$SHOGI_DATA/teachers"
  if [[ -f "$data/new_data.bin" && ! -s "$data/new_data.bin" ]]; then
    exit 0
  fi
  mkdir -p "$data/tmp"

  # 既存の教師に無い局面を抽出する
  cargo run --release -p tools --bin psv_dedup_bloom -- \
    --reference "$data/existing_deduped_shuffled.bin" \
    --input "$data/new_data.bin" --output "$data/unique_new.bin"

  # 既存の教師の後ろに差分をつなぐ
  cat "$data/existing_deduped_shuffled.bin" "$data/unique_new.bin" > "$data/combined.bin"

  # 結合した全体をシャッフルする
  TMPDIR="$data/tmp" cargo run --release -p tools --bin shuffle_psv -- \
    --input "$data/combined.bin" --output "$data/final_deduped_shuffled.bin" \
    --seed 42 --chunk-size 1000000000
)
```

- [psv_dedup_bloom](psv_dedup_bloom.md) は既存の教師を全件読み、書き直さずに差分を作ります。新しい教師の中の重複も除きます。新規の局面が偽陽性で落ちると困るときは、上の括弧内で `psv_dedup_bloom` を [psv_dedup_partition](psv_dedup_partition.md) に替え、`--input` と同じ行の末尾に `--temp-dir "$data/psv_tmp"` を追加します。このディレクトリは分割専用にしてください。
- `cat A B >> A` のように入力と出力を同じファイルにしないでください。
- [shuffle_psv](shuffle_psv.md) はこの例では 10 億件以下なら全件をメモリに読みます。大きな入力では、先にメモリと一時ディスクの空きを確認してください。

## 件数を確かめて中間ファイルを片付ける

差分抽出の `Output records` が追加件数です。既存の件数と足して 40 倍した値が、結合後とシャッフル後のファイルのバイト数に一致することを確かめてください。

途中で止まったら、通常は完成している直前のファイルから次のコマンドをやり直します。完全一致方式（`psv_dedup_partition`）で差分抽出の Phase 2 が中断した場合は、[Phase 2 の中断から再開する](psv_dedup_partition.md#phase-2-の中断から再開する) に従ってください。再開記録があると通常のコマンドは実行できません。同じ一時ディレクトリと出力先を指定して `--dedup-only --resume` で再開します。

```bash
(cd "$SHOGI_DATA/teachers" && wc -c existing_deduped_shuffled.bin unique_new.bin combined.bin final_deduped_shuffled.bin)
```

確認後に `unique_new.bin` と `combined.bin` を削除できます。元の `new_data.bin` は不要になった場合だけ削除してください。

## メモリとディスクの見積もり

ブルームフィルタで既存 146 億件に新規 19 億件を加えるとき、偽陽性率の目標が 0.001 ならフィルタは約 28 GiB です。差分用の空きは新規入力のサイズまでで済みます。時間の目安は既存の読み込みに 85 分、新規の処理に 15 分で計約 100 分です。

完全一致方式では、差分の出力先に加えて、既存の教師（参照）と新規入力の合計程度の一時領域が必要です。[分割時の空き容量の見積もり](psv_dedup_partition.md#ディスク) も確認してください。

結合後が約 165 億件（約 617 GiB）なら、シャッフルには結合した入力・同じ大きさの一時ファイル・出力で計約 3 倍の領域を使います。既存・新規・差分のファイルは別に残ります。Linux の既定の `/tmp` ではルートファイルシステムの空きが足りないことがあるので、入力と同じ高速なディスクに一時ディレクトリを作り、`TMPDIR` で指定します。

### チャンクサイズの選び方

1 チャンクの件数 × 40 バイトを目安に、メモリに余裕を持って収まる大きな値を選びます。

| メモリ | 推奨 `--chunk-size` | チャンクメモリ |
|---|---|---|
| 32 GiB | 500,000,000 | 約 18.6 GiB |
| 64 GiB | 1,000,000,000 | 約 37.3 GiB |
| 128 GiB | 2,000,000,000 | 約 74.5 GiB |
| 256 GiB | 4,000,000,000 | 約 149.0 GiB |

Pass 2 では複数チャンクを並列処理しますが、バッチは Pass 1 後の各チャンクの実ファイルサイズ、チャンクごとの 8 MiB 読み込みバッファ、利用可能メモリの 70% に基づいて自動編成されます。Linux コンテナでは cgroup の残量も上限に反映します。メモリ不足の場合は処理開始前と Pass 1 後の実サイズ確認時にエラーで停止します（`--force` で強制続行可能）。

## 547 GiB に 70 GiB を加えた例

32 コア、メモリ 128 GiB、Samsung SSD 990 PRO 4 TB（NVMe）の環境で、既存の DL水匠15b の教師 146.6 億件に、DL水匠で再評価した Aoba の教師 18.8 億件を加えた例です。フィルタは 27.7 GiB で、新規入力の 0.92% を重複と判定し、99.08% を追加しました。シード 42、チャンクサイズ 10 億件で 17 チャンクに分かれ、シャッフルは計 60 分です。

| ステップ | 処理時間 | I/O 量 | ボトルネック |
|---|---|---|---|
| 差分抽出 | 96 分 | 読み 617 GiB + 書き 70 GiB | ディスク読み込み (3.0M rec/s) |
| 結合 (cat) | 18 分 | 読み 617 GiB + 書き 617 GiB | ディスク I/O |
| シャッフル Pass 1 | 30 分 | 読み 617 GiB + 書き 617 GiB | ディスク I/O (17 ファイル同時書き込み) |
| シャッフル Pass 2 | 30 分 | 読み 617 GiB + 書き 617 GiB | チャンクシャッフル (CPU) + ディスク I/O |
| **合計** | **約 3 時間** | | |
