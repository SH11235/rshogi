# 再現方法と検証範囲

どちらの開発ブランチにも書き込まない。Linux x86_64、AVX512F/BW/VNNI、AVX2、Python 3.10以降とNumPy、Rust 1.99.0、nightly-2026-04-03 を使用。setup.sh 実行済みなら下記の mkdir と git archive は不要。ブランチにはリポジトリ、数GBの中間モデル、バイナリを含めていない。

```bash
mkdir engine train
git -C /path/to/rshogi archive 5ae892a42fc7b92be3f3537b7ddd04a12d60de97 | tar -x -C engine
git -C /path/to/tatara archive c0b31c7db8ae7d6a6501af1993c3a126ff3dd250 | tar -x -C train
# 初回のみ必要な依存を用意。gen.sh はオフラインビルド。
(cd train && cargo +nightly-2026-04-03 fetch --locked)
RUSTUP_TOOLCHAIN=1.99.0 bash reproduce.sh
```

上記は全13バイナリを直列に生成する。並列実行する場合はビルド先ごとにソースも分ける。今回の測定は複数コピーを使用。runbuild.sh が書き換えるのは使い捨ての engine のみ。既存の作業ツリーを engine にリンクしないこと。*.original は試作前の内容として保存する。少数構成で再テストする場合の例を示す。

```bash
mkdir -p bin data logs
bash gen.sh && python3 activate.py && bash ids.sh
for v in base cross check; do bash runbuild.sh "$v"; done
python3 validate.py base cross check
NODES=15000 ROUNDS=20 bash measure.sh base cross
```

- 実験は FT1536、HalfKaHmMerged、Full ID0、DenseConcat 16×64、QA255、FV_SCALE=14、16バケットを固定。USIのバケット上書きは行わない。各方式を専用ビルドし、探索中に方式を選択する実行時スイッチは追加していない。
- base / t768 / full は現行の部分512、部分768、独立1536。own は自己512、cross は両視点512、cross768 は両視点768。fastbase と fastcross は二乗活性だけ追加最適化した比較。check、checkown、check768 は対応する試作と別計算の加算後配列から得た16個のFC0出力を探索中の融合経路で毎回照合。時間比較には使わない。
- model.rs は乱数シード固定で学習していない評価関数を出力する。速度用は各視点の最初の256積以外のFC0係数を0にして全構成が同じ木を探索できるようにした。追加列のFT重みや差分更新とSIMD積は計算する。機能確認用のactive系では全域に係数を入れ、activate.py で同じ後段を各幅にコピーする。フォーマット上の方式識別は未実装。試作版は環境変数 SYNTHETIC_ONLY=1 が必要。製品・実戦・既存netへの流用不可。
- test.sfen とそこから生成する test.psv は同一順。先頭4件は成小駒の反例等、次の100件はtataraのサンプル、350件は合法手による変化から抽出、末尾32件は全バケットを狙った合成配置。独立な対局数ではない。ids.rs は tatara から手番・相手の順で特徴を取り出す。oracle.py は今回のモデルに限って単バイトの重みLEB128と可変長のバイアスを読み、NumPyの整数演算で出力を再計算する。値域はi16の加算で溢れない範囲。汎用モデルリーダーではない。
- bench.py は単スレッド・CPU固定・USI_Hash=32、各局面で usinewgame、isready の完了後、go nodes から bestmove の受信までを測る。方式の順をランダムにし、偶奇の2周で逆順にする。logs/timing.jsonl は [周,方式,局面番号,nodes,経過ns,最終探索情報,プロセスCPU時間ns]。後者はLinuxのプロセスCPUクロック。summary.py は各対でnodes・評価値・PV等を照合し、2周単位の総ノード/総秒の比を集計。bootstrapは2周ブロックを復元抽出した中央値の2.5–97.5百分位であり、VMの時間変動やCPU差を補正できない。break-even は -320 ln(速度比) の参考値。
- 主要計算は engine の ls_l1_kernel.rs への変更を生成する prepare.py、後段は fast.py と pair.rs。通常評価のAVX-512 VNNI融合経路に限定。diagnostics、非融合経路、学習用CUDA、モデル形式、配布用editionは対象外。AVX2の独立検証は ../head/ 参照。

## 追試

fixed と fixed768 は、追加列で利きを使わず、先頭の利き入りブロックの幅を試作同様に定数にした対照。repeatの独立測定はheadのみ。replicate.sh は各局面ごとに順をランダムにした往復で測定する。base_2 と cross_2 はそれぞれ同じ実行ファイル・重みを別プロセスに読み込む。CPU_INDEX=0 は使用可能な論理CPUの最初、初回測定の既定値は最後。今回の初回はCPU 4、追試はCPU 0。audit.py で件数・順序・探索結果を検証する。

`bash ids.sh && python3 hm.py` は両視点の抽出IDを独立に照合する。geometry の full.perm と full.threshold は geometry 内で bash run.sh tables を実行して作成。手番視点での正規化後に反対視点を復元する置換を、両玉の反転フラグの一致・不一致に分けて検証する。logs/own.scores と logs/cross.scores は検証済みの合成重みでの静的評価値。
