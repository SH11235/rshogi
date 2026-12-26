#!/bin/bash
set -eu
cd "$(dirname "$0")"
for opt in avx2 vnni; do
    if [ -x ./"$opt" ]; then
        taskset -c "${1:-0}" ./"$opt" 301 128 > "$opt.csv"
    fi
done
