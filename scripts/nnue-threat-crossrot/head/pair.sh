#!/bin/bash
set -eu
cd "$(dirname "$0")"
export TMPDIR="$PWD"
rustc -O -C target-cpu=x86-64-v3 pair.rs -o pair-avx2
./pair-avx2 >pair.csv
if grep -Eq 'avx512_vnni|avx512vnni' /proc/cpuinfo; then
    rustc -O -C target-cpu=x86-64-v4 -C target-feature=+avx512vnni pair.rs -o pair-vnni
    ./pair-vnni >>pair.csv
fi
