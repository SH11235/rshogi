set -eu
cd "$(dirname "$0")"
export RUSTUP_TOOLCHAIN=nightly-2026-04-03
d=train/target/release
rustc --edition 2024 -O ids.rs -L dependency=$d/deps --extern shogi_features=$d/libshogi_features.rlib --extern shogi_format=$(ls $d/deps/libshogi_format-*.rlib|head -1) -o ids
PYTHONPATH=../features python3 -B -c 'from pack import pack,Path; Path("test.psv").write_bytes(b"".join(map(pack,Path("test.sfen").read_text().splitlines())))'
./ids >ids.jsonl
