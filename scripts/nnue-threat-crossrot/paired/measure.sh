#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
test $# -gt 0 || set -- base cross own t768 cross768 full fastbase fastcross
python3 bench.py "${NODES:-15000}" "${ROUNDS:-20}" "$@" >logs/timing.jsonl 2>logs/timing.err
python3 audit.py logs/timing.jsonl "${ROUNDS:-20}" "$@"
python3 summary.py logs/timing.jsonl >logs/results.txt
cat logs/results.txt
