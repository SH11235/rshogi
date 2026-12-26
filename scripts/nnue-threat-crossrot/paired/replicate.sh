set -eu
cd "$(dirname "$0")"
vs=(base cross fixed t768 cross768 fixed768 full own fastbase fastcross base_2 cross_2)
CPU_INDEX=0 ORDER_SEED=159 python3 replicate.py 25000 24 "${vs[@]}" >logs/replicate.jsonl 2>logs/replicate.err
python3 audit.py logs/replicate.jsonl 24 "${vs[@]}"
python3 summary.py logs/replicate.jsonl >logs/replicate.txt
