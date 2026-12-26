set -eu
cd "$(dirname "$0")"/train
export RUSTUP_TOOLCHAIN=nightly-2026-04-03 CARGO_PROFILE_RELEASE_DEBUG=0
cargo build --offline --locked --release -p shogi-features -p nnue-format
rustc --edition 2024 -C opt-level=3 ../model.rs -L dependency=target/release/deps --extern nnue_format=target/release/libnnue_format.rlib --extern shogi_features=target/release/libshogi_features.rlib -o ../gen
cd ..
./gen
