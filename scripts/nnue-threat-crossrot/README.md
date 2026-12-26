# 両視点のThreatでFT1536の全列を使う試作

[設計と測定結果](https://github.com/SH11235/rshogi-notes/tree/main/rshogi/20261224-nnue-threat-crossrot)。このブランチの通常ビルドは変更していない。試作は隔離コピーに [prepare.py](paired/prepare.py) で方式ごとのRustコードを生成する。学習済みモデルを使う本番版ではない。

```bash
cd scripts/nnue-threat-crossrot
bash setup.sh /path/to/tatara
cd paired
(cd train && cargo +nightly-2026-04-03 fetch --locked)
RUSTUP_TOOLCHAIN=1.99.0 bash reproduce.sh
```

[ビルド条件と一部構成の試験](paired/README.md)。setup.sh は初回だけ実行する。浅いクローンでは固定コミットの取得が必要。実験用の合成モデルとログは生成先でgit管理外になる。

- paired はAVX-512 VNNIの実エンジン比較。hm.py は geometry の表生成後に実行する。
- head はAVX2・VNNI単体試験と数値微分。head 内で bash run.sh、bash pair.sh、python3 adjoint.py を実行する。
- geometry は重み行の再配置と9ビット加算。paired の学習側ライブラリを作成後に RUSTUP_TOOLCHAIN=nightly-2026-04-03 bash run.sh を実行する。
- features は成小駒の素性の検証。rshogi-core の threat512_compact_direct と nnue-progress-diff を有効にした debug rlib ディレクトリを DEP に指定して bash run.sh を実行する。
