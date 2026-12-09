# verify_nnue_accumulator

LayerStacks ネットは最大 64 bucket（PSQT 付きは最大 32）に対応します。

LayerStacks の accumulator 更新を refresh と照合します。
使用可能な引数は `verify_nnue_accumulator --help` を参照してください。

ヘッダに `ls_bucket=` がある場合は routing オプションを省略すると spec が適用されます。
spec がない場合に指定する `--ls-bucket-mode` は `progresskpabs`、`progresskpabsq16`、`kingrank9` に対応します。
`progresskpabsq16` の係数は f64 形式の progress.bin が必要です。
詳細は [routing 対応表](nnue-routing.md) を参照してください。

モデルの読み込みには静的 LayerStacks 専用の reader を使います。同じビルドの他 crate
経由で universal edition の `nnue-runtime-dimensions` が feature 統合されていても、
LayerStacks net を静的構造のまま読み込めます。

L2=64 モデルの検証には、ビルド時に `--features layerstacks-1024x15x64`、`--features layerstacks-1536x15x64`、
`--features layerstacks-2304x15x64` または `--features layerstacks-3072x15x64` をモデルに合わせて追加する。

LayerStacks-DenseConcat 1536-16-64 と 2304-16-64 では、`--no-default-features` と
FT 幅・Threat 幅に合う [DenseConcat 専用 edition](eval_sfens.md#layerstacks-denseconcat) を指定する。

起動時の bucket 数・係数の組合せと入力エラー時の扱いは、[native routing の設定条件](nnue-routing.md#起動時の設定条件)を参照してください。
