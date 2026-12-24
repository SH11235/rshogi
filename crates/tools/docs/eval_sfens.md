# eval_sfens — SFEN 局面集の静的評価と中間値を出力

LayerStacks NNUE で局面ごとの bucket、生の出力、評価値を求め、標準出力に TSV で書きます。局面集全体の活性の飽和を調べるときは [nnue_saturation](nnue_saturation.md) を使います。

## クイックスタート

```bash
echo 'lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1' > sample.sfens
cargo run --release -p tools --bin eval_sfens -- \
  --nnue "$SHOGI_DATA/nnue/spec-model.bin" --sfens sample.sfens
```

- 上の例はヘッダに `ls_bucket=ownking:2/3/7+oppking:2/3/7` などの指定があるモデル用です。エンジンと同じ規則で自動選択します。最大 64 bucket（PSQT 付きは最大 32）、`ls_bucket=` は最大 3 軸に対応します。
- ヘッダに指定が無いときは学習時の振り分けを指定してください。既定では先頭 10 行だけを読みます。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | 必須 | LayerStacks モデル |
| `--sfens PATH` | 必須 | 1 行に 1 局面を書いた SFEN ファイル |
| `--count N` | `10` | 先頭から読む行数。空行も数えるが評価しない |
| `--bucket-mode MODE` | — | ヘッダに指定が無ければ `progresskpabs`（省略時）、`progresskpabsq16`、`kingrank9`（格納数 9、進行度の引数と併用不可） |
| `--progress-buckets N` | — | 進行度方式で必須。学習時の bucket 数（1 以上、格納数以下） |
| `--progress-coeff PATH` | — | 進行度係数（リトルエンディアンの f64）。進行度方式で 2 bucket 以上なら必須 |
| `--dump-debug-first` | off | 最初に評価した局面の中間値を標準エラー出力に出す |

ヘッダに `ls_bucket=` がある場合、`--bucket-mode progresskpabs` を明示してもヘッダを優先します。ほかの方式や `--progress-buckets`、`--progress-coeff` を指定すると競合エラーになります。

## ヘッダに振り分けの指定が無いとき

進行度方式で 8 bucket を使う例です。玉の段で選ぶ 9 bucket のモデルでは、進行度の引数を外して `--bucket-mode kingrank9` を指定します。

```bash
cargo run --release -p tools --bin eval_sfens -- \
  --nnue "$SHOGI_DATA/nnue/model.bin" \
  --sfens sfens.txt \
  --progress-coeff "$SHOGI_DATA/progress/progress.bin" \
  --progress-buckets 8 \
  --count 10
```

進行度係数の再読み込みと、bucket 数や係数の指定が合わない場合の扱いは [LayerStacks の振り分け](nnue-routing.md#起動時の設定条件) を参照してください。

## 出力の読み方

| 列 | 意味 |
|---|---|
| `sfen` | 入力局面 |
| `bucket` | 選んだ bucket の番号 |
| `raw` | PSQT の加算と尺度の適用前の後段出力 |
| `score` | 内部の評価値（歩 = 90） |
| `score_cp` | cp 換算した評価値（歩 = 100） |

`--dump-debug-first` では駒 FT の累積値を表示します。L1 ではモデルの QA（127 または 255）と Threat 設定を反映した入力で、全結合層の SIMD 計算とスカラー計算を比較します。

Linux で重み用の共有メモリを新たに確保できないときは、プロセス内のメモリに保持します。

## L2=64 の SplitSkip モデル

L2=64 の SplitSkip モデルでは寸法に合わせて `--features layerstacks-1024x15x64`、`--features layerstacks-1536x15x64`、`--features layerstacks-2304x15x64`、`--features layerstacks-3072x15x64` のいずれかをビルド時に指定します。寸法はショートカットを除いて数えます。L2 の中間出力も指定した幅で計算します。

HalfKA_hm merged 1536x15x64 (ヘッダーの実寸法は 1536x16x64)、Threat 幅 512 のモデルは次のようにビルドします。

```sh
cargo build --release -p tools --bin eval_sfens --no-default-features \
  --features layerstack-arch,layerstacks-1536x15x64,ft-halfka_hm_merged,nnue-threat,rshogi-core/threat-width-512,rshogi-core/mode-specific
```

## LayerStacks-DenseConcat

FT の種類・FT 幅・Threat 幅・ThreatProfile の ID に合う [DenseConcat 専用 edition](../../../docs/build.md#layerstacks-denseconcat) を指定します。
以下は 768-16-64 の部分幅 Threat 256 の例です。

```sh
cargo run --release -p tools --bin eval_sfens --no-default-features \
  --features edition-layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256 -- \
  --nnue "$SHOGI_DATA/nnue/<dense-concat>.bin" --sfens sfens.txt --count 10
```

上の例はヘッダーに `ls_bucket=` があるモデル用です。ヘッダーに指定がなければ学習時の振り分けの引数を加えます。
Threat なしなら feature の末尾は `none`、全幅なら `threat` です。部分幅はモデルの `ThreatWidth=` に合う末尾を選びます。
DenseConcat の `raw` は Threat を含む `fc_2 + skip` で、PSQT の加算とスケーリングの前の整数値です。
tatara の `--debug` が出す `bucket` と `raw`、内部スケールの `score` を照合します。

## tatara との手動照合

以下は HalfKA_hm merged 1536x15x64、Threat・PSQT なしの `ls_bucket=` 付きモデルを照合する例です。
rshogi のルートで実行します。`NETS` に比較する `.bin` のパスを並べ、`EXTRA_SFENS` に
平手初期局面と玉を進めた局面から合法手をランダムに指して採取した SFEN ファイルを指定します。
組み込みの照合用 4 局面 だけで試す場合は `EXTRA_SFENS=/dev/null` を指定します。

```bash
set -e
export CARGO_BUILD_JOBS=8
cargo build --release -p tools --bin eval_sfens --no-default-features \
  --features rshogi-core/edition-layerstacks-halfka_hm_merged-1536x15x64-none,layerstack-arch,layerstacks-1536x15x64,ft-halfka_hm_merged
(cd /path/to/tatara && cargo build --release -p eval-sfen --target-dir /path/to/tatara-evalsfen-target)
export TATARA_EVAL=/path/to/tatara-evalsfen-target/release/eval_sfen
export RSHOGI_EVAL=target/release/eval_sfens
export EXTRA_SFENS=/path/to/generated.sfens
export FV_SCALE=14
NETS=("$SHOGI_DATA/nnue/<first-model>.bin" "$SHOGI_DATA/nnue/<second-model>.bin")

uv run python - "${NETS[@]}" <<'PY'
import csv
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sentinel = Path("crates/tools/docs/fixtures/search_only_sentinel_4pos.txt")
positions = [line.split(" | ", 1)[1] for line in sentinel.read_text().splitlines()
             if " | " in line and not line.startswith("#")]
positions += [line.strip() for line in Path(os.environ["EXTRA_SFENS"]).read_text().splitlines()
              if line.strip()]
scale = os.environ["FV_SCALE"]

with tempfile.TemporaryDirectory() as temp:
    sfens = Path(temp) / "positions.sfens"
    sfens.write_text("\n".join(positions) + "\n")
    for net in sys.argv[1:]:
        output = subprocess.check_output(
            [os.environ["RSHOGI_EVAL"], "--nnue", net, "--sfens", sfens,
             "--count", str(len(positions))], text=True)
        rows = list(csv.DictReader(io.StringIO(output), delimiter="\t"))
        reference = subprocess.run(
            [os.environ["TATARA_EVAL"], "--nnue-file", net, "--fv-scale", scale, "--debug"]
            + [arg for sfen in positions for arg in ("--sfen", sfen)],
            check=True, text=True, capture_output=True)
        traced = [line.split("\t") for line in reference.stderr.splitlines()
                  if "\tbucket=" in line]
        scores = reference.stdout.splitlines()
        if len(rows) != len(traced) or len(rows) != len(scores) or len(rows) != len(positions):
            raise SystemExit(f"{net}: unexpected number of evaluation rows")
        for sfen, row, trace, score in zip(positions, rows, traced, scores):
            expected = (sfen, trace[1].split("=")[1], trace[2].split("=")[1], score)
            actual = (row["sfen"], row["bucket"], row["raw"], row["score"])
            if trace[0] != sfen or actual != expected:
                raise SystemExit(f"{net}: {sfen}: expected {expected}, got {actual}")
        buckets = sorted({int(row["bucket"]) for row in rows})
        print(f"{net}: {len(rows)}/{len(positions)} match, buckets={buckets}")
PY
```

tatara の標準出力は `raw / FV_SCALE` の整数値なので rshogi の `score` 列と照合します。
`--debug` が出す bucket と raw も各局面で一致することを検査します。
