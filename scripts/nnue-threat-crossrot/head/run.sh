#!/bin/bash
set -eu
cd "$(dirname "$0")"
export TMPDIR="$PWD"
for opt in avx2 vnni; do
  flags='-march=x86-64-v3'
  if [ "$opt" = vnni ]; then
    grep -Eq 'avx512_vnni|avx512vnni' /proc/cpuinfo || continue
    flags='-march=x86-64-v4 -mavx512vnni'
  fi
  g++ -std=c++20 -O3 $flags -fno-lto -falign-functions=64 head.cc -o "$opt"
  ./"$opt" "${1:-9}" "${2:-4096}" > "$opt.csv"
done
