#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export TMPDIR="$PWD"
mkdir -p data
mode=${1:-all}
if [[ "$mode" == all || "$mode" == tables ]]; then
    python3 -B enumerate.py
    python3 -B orbit.py
    [[ "$mode" != tables ]] || exit 0
fi
if [[ "$mode" == all || "$mode" == cross ]]; then
    T=${TATARA_RELEASE:-../paired/train/target/release}
    shopt -s nullglob
    formats=("$T"/deps/libshogi_format-*.rlib)
    [[ -f "$T/libshogi_features.rlib" && ${#formats[@]} == 1 ]] || {
        echo 'Set TATARA_RELEASE to the release directory containing libshogi_features.rlib and deps/libshogi_format-*.rlib for the same Rust toolchain.' >&2
        exit 1
    }
    rustc --edition 2024 -O -L "dependency=$T/deps" --extern "shogi_features=$T/libshogi_features.rlib" --extern "shogi_format=${formats[0]}" cross.rs -o cross
    ./cross | tee data/cross.txt
    [[ "$mode" != cross ]] || exit 0
fi
if [[ "$mode" == all || "$mode" == bench ]]; then
    python3 -B layout.py
    for arch in avx2 avx512; do
        if [[ "$arch" == avx2 ]]; then
            grep -qw avx2 /proc/cpuinfo || continue
            flags=(-march=x86-64-v3)
        else
            grep -qw avx512_vnni /proc/cpuinfo || continue
            flags=(-march=x86-64-v4 -mavx512vnni)
        fi
        g++ -std=c++20 -O3 "${flags[@]}" fold.cpp -o fold-"$arch"
        ./fold-"$arch" | tee data/fold-"$arch".txt
        g++ -std=c++20 -O3 "${flags[@]}" bench.cpp -o bench-"$arch"
        ./bench-"$arch" add | tee data/bench-"$arch".txt
        ./bench-"$arch" wide | tee data/wide-"$arch".txt
    done
else
    echo 'usage: ./run.sh [tables|cross|bench|all]' >&2
    exit 2
fi
