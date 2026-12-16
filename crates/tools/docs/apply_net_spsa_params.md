# apply_net_spsa_params — 調整した係数の差分を LayerStacks に反映

SPSA で決めた差分（delta）を元の LayerStacks NNUE に加え、新しい `.bin` を作ります。新しいモデルは差分を指定せずに同じ係数で使えます。

## クイックスタート

[generate_net_spsa_params](generate_net_spsa_params.md) で作った初期ファイルから、調整に使ったモデルの SHA-256 を取り出します。`spsa` の `state.params` と `final.params` には各行末の `// base=...` は残りますが、SHA-256 を含む先頭の `#` コメント行は引き継がれません。初期ファイルを保管しておいてください。

```bash
expected_net_sha256="$(sed -n 's/^# .*sha256=\([[:xdigit:]]\{64\}\).*/\1/p' spsa_params/net.params)"
test "${#expected_net_sha256}" -eq 64 && \
cargo run --release -p tools --bin apply_net_spsa_params -- \
  --nnue "$SHOGI_DATA/nnue/model.bin" \
  --params runs/spsa/net-example/final.params \
  --expected-net-sha256 "$expected_net_sha256" \
  --output "$SHOGI_DATA/nnue/tuned.bin" \
  --report runs/spsa/net-example/finalize.json
```

出力先のディレクトリは先に用意します。モデルとレポートには、どちらの入力とも重ならない別々のパスを指定してください。モデルとレポートのどちらも、出力ファイルにシンボリックリンクは指定できません。

## オプション

| オプション | デフォルト | 説明 |
|---|---|---|
| `--nnue PATH` | 必須 | 元の LayerStacks NNUE（`.bin`） |
| `--params PATH` | 必須 | 調整後の差分を含む `.params` |
| `--output PATH` | 必須 | 差分を反映した `.bin` の保存先 |
| `--expected-net-sha256 HEX` | — | 元のモデルの SHA-256（16 進 64 桁）。入力の `.params` に記録が無いときは原則必須 |
| `--allow-net-mismatch` | off | 照合元が無い場合や元のモデルとハッシュが異なる場合も適用する |
| `--report PATH` | — | 適用結果を JSON でも保存する |

## 入力モデルの照合

`.params` の `#` 行に `sha256=...` があれば、`--nnue` の SHA-256 と照合します。大文字と小文字は区別しません。

- 照合元が無いときやモデルが異なるときはエラーです。出所を照合せずに適用する場合や、意図的に別のモデルへ適用する場合に限り `--allow-net-mismatch` を使います。
- 不正な SHA-256、コメント同士の食い違い、コメントと `--expected-net-sha256` の食い違いは、この指定でもエラーです。

## 差分の読み方

`value` 列の小数を四捨五入して整数にします。非有限値や丸めた結果が `i32` の範囲外になる値、空のファイルは拒否します。有効な行には `int` 型の `SPSA_NET_` で始まる係数名が要ります。通常の探索パラメータを混ぜるとエラーです。

`[[NOT USED]]` の行は適用しませんが、重複の検査には含めます。同名の行や、番号の先頭のゼロなど表記だけが違う同じ係数の行は、元の行番号を示して拒否します。後の行を優先したり合算したりせず、自動修正もしないので、使う行を 1 行だけ残してください。

## 書き換えと検証

エンジンと同じように、差分を足した値が格納型の範囲を超えたら上限か下限にそろえます。

- 出力層と第 2 全結合層の重み（`i8`）、出力層のバイアス（`i32`）は、対象のバイトだけを書き換えます。
- Feature Transformer は Split・Combined ともに読み込み時にバイアスだけを展開し、`i16` の範囲に収まるか検査します。丸め後に 0 以外の `ft_b` の差分がある場合だけ、符号付き LEB128 の最短表現を検査し、加算後に最短表現で書き直します。Combined のサイズは新しいバイアスの長さと元の重みの長さの合計です。
- ヘッダ、アーキテクチャ文字列、Feature Transformer の重み、PSQT、Threat、対象外の bucket とテンソルはそのままコピーします。適用する差分が無いかすべて 0 なら、ファイル全体がバイト単位で一致します。

入力と同じバージョン、アーキテクチャ、LEB128 ブロック構成を保ちます。専用の読み込み処理とエンジンとの等価性テストで形式を確認しており、tatara の `net_to_yo` に渡せます。YaneuraOu への変換は tatara 側で実機確認してください。

## 出力の読み方

標準出力に適用数（`applied`）、非ゼロの差分の数（`nonzero`）、上下限にそろえた数（`clamped`）、出力の SHA-256（`output_sha256`）を表示します。`--report` の例です。

```json
{
  "applied_count": 128,
  "clamped_count": 2,
  "nonzero_delta_count": 117,
  "input_sha256": "...",
  "output_sha256": "...",
  "source": {
    "nnue": "/path/to/model.bin",
    "params": "runs/spsa/net-example/final.params"
  }
}
```

`applied_count` は無効行を除いた行数で、差分が 0 の行も含みます。`nonzero_delta_count` は丸めた後に差分が 0 でない行数、`clamped_count` は格納型の上下限で切り詰めた回数です。

## 保存とメモリ

入力モデルは一度開き、同じファイルを巻き戻してハッシュ計算、構造の確認、差分の適用に使います。入出力の SHA-256 は順に読みながら計算します。転送用のバッファは 1 MiB です。モデルのうちメモリに保持するのは展開・再符号化したバイアスと全 bucket の全結合層のデータで、Feature Transformer の重みやモデル全体を読み込む必要はありません。

各出力先と同じディレクトリに一時ファイルを作ります。モデルをビルド時の機能に依存しない読み込み処理で開き直し、末尾に余りが無いことと、対象の係数が入力から計算した期待値と一致することを確かめます。書き込みや検証に失敗しても、最終パスに書きかけのファイルは残りません。

モデルを先にリネームして確定し、レポートの保存先がモデルと同じ実体を指していないことを再確認してからレポートを確定します。ここで重複が分かるとエラーになります。確定したモデルは残り、新しいレポートは保存しません。

## 台帳

実験台帳には、入出力の `.bin` のパスと SHA-256、`final.params` のパス、実行を識別する名前と乱数シード、適用数・非ゼロの差分の数・切り詰めた数、独立したシードでの SPRT の結果を残してください。
