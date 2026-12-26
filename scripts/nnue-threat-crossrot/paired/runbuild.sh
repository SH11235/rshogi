#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")"
d="$PWD"
python3 fast.py "$1"
python3 prepare.py "${1#fast}"
cd engine
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-3}
ed=edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512
case "$1" in full) ed=${ed%512};; *768) ed=${ed%512}768;; esac
cargo build --locked --profile production -p rshogi-usi --no-default-features --features "$ed${2:+,$2}" >"$d/logs/$1.log" 2>&1
cp target/production/rshogi-usi "$d/bin/$1"
