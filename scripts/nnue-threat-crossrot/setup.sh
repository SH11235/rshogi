#!/usr/bin/env bash
# Create a throwaway copy for code generation. Never patch the current checkout.
set -euo pipefail
cd "$(dirname "$0")"
tatara=$(realpath "${1:?Specify the tatara checkout}")
engine=5ae892a42fc7b92be3f3537b7ddd04a12d60de97
trainer=c0b31c7db8ae7d6a6501af1993c3a126ff3dd250
git cat-file -e "$engine^{commit}"
git -C "$tatara" cat-file -e "$trainer^{commit}"
for d in paired/engine paired/train; do
    if [[ -e "$d" || -L "$d" ]]; then echo "Already exists: $d" >&2; exit 1; fi
done
mkdir paired/engine paired/train
git -C ../.. archive "$engine" | tar -x -C paired/engine
git -C "$tatara" archive "$trainer" | tar -x -C paired/train
