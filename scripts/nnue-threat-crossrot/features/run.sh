#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export PYTHONDONTWRITEBYTECODE=1 TMPDIR="$PWD"
for f in experiment witness sequence inference; do bash build "$f"; done
bash build_tatara training
./experiment > paths.tsv
./witness > witness.txt
./sequence > sequence.txt
python3 pack.py
./training >train.tsv
./inference >check.txt
python3 fold.py >fold.txt
python3 analyse.py >metrics.md
cat check.txt fold.txt sequence.txt
