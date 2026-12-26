#!/bin/bash
# Run in a fresh experiment directory, with original sources under engine/ and train/.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p data bin logs
bash gen.sh
python3 activate.py
bash ids.sh
vs=(fixed fixed768 base full cross768 check cross t768 own check768 checkown fastbase fastcross)
for v in "${vs[@]}";do bash runbuild.sh "$v";done
python3 validate.py "${vs[@]}" >logs/validated.out 2>logs/validated.err
cat logs/*.active >logs/all.jsonl
python3 summary.py logs/all.jsonl active >logs/active.txt
bash measure.sh
bash replicate.sh
