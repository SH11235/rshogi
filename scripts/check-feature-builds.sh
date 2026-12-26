#!/usr/bin/env bash
# 既定 feature では一度もコンパイルされない構成を `cargo check` で検査する。
#
# workspace の clippy / test は既定 feature だけを対象にするため、
# 配布に使う固定 edition や opt-in feature でだけ生きる cfg 経路の破損はそこでは見つからない。
# ここでは全 edition と opt-in feature を個別に check し、失敗した構成をまとめて報告する。
# 検査できるのはコンパイルの成否だけで、各構成のテスト実行は含まない。
#
# 使い方:
#   bash scripts/check-feature-builds.sh           # 1 構成ずつ順に検査
#   CHECK_JOBS=4 bash scripts/check-feature-builds.sh
#                                                  # rshogi-usi / rshogi-core の構成を 4 並列で検査
# 失敗した構成は、表示された `cargo check ...` をそのまま実行すれば再現できる。
# fixed-search-params の構成だけは、環境変数 RSHOGI_EMBED_SPSA_PARAMS に
# crates/rshogi-core/tests/fixtures/fixed_search_params.params の絶対パスも要る。
# CI は RUSTFLAGS に `-D warnings` を足して実行するため、warning による失敗を
# 再現するときは同じ指定を付ける。
set -u

cd "$(dirname "$0")/.." || exit 1

jobs=${CHECK_JOBS:-1}
target_dir=${CARGO_TARGET_DIR:-target}
fixed_params=${PWD}/crates/rshogi-core/tests/fixtures/fixed_search_params.params
engine_configs=()
tools_configs=()
work_dir=$(mktemp -d)
trap 'rm -rf -- "${work_dir}"' EXIT

# 検査する構成を登録する。tools は 1 構成の中でターゲットごとに並列化されるので分けておく。
run() {
  if [ "$2" = tools ]; then
    tools_configs+=("$*")
  else
    engine_configs+=("$*")
  fi
}

# 1 構成を検査し、出力をまとめて表示する (並列に走る他の構成の出力と混ぜない)。
# 成功した構成だけ印を残し、途中で止まった構成も失敗として数えられるようにする。
check() {
  local dir=$1 name=$2 config=$3 args output
  local -a vars=(CARGO_TARGET_DIR="${dir}")
  read -ra args <<< "${config}"
  if [[ ${config} == *fixed-search-params* ]]; then
    vars+=(RSHOGI_EMBED_SPSA_PARAMS="${fixed_params}")
  fi
  if output=$(env "${vars[@]}" cargo check "${args[@]}" 2>&1); then
    touch "${work_dir}/${name}.ok"
  else
    output+=$'\n'"::error::失敗: cargo check ${config}"
  fi
  printf '::group::cargo check %s\n%s\n::endgroup::\n' "${config}" "${output}"
}

# rshogi-usi の全 edition。一覧は Cargo.toml の [features] から取り、追加時の更新漏れを防ぐ。
# rshogi-core にだけ定義した edition はここに現れない。
editions=$(awk '/^\[features\]/{f=1;next} /^\[/{f=0} f && /^edition-[^ ]+ *=/{print $1}' \
  crates/rshogi-usi/Cargo.toml)
if [ -z "${editions}" ]; then
  echo "::error::crates/rshogi-usi/Cargo.toml から edition を取得できない"
  exit 1
fi
for edition in ${editions}; do
  run -p rshogi-usi --all-targets --no-default-features --features "${edition}"
done

# 既定 edition へ単独で追加できる opt-in feature (rshogi-usi と rshogi-core の両方にあるもの)。
# 新しい opt-in feature を足したらこの一覧にも追加する。
# nnue-progress-diff は preset mode では対応 edition に限定されるため、この一覧には含めない。
# threat-profile-* のうち edition に含まれるものも同様で、
# どの edition にも含まれない threat-profile-cross-side だけをここで検査する。
for feature in prepacked-nnue search-stats nnue-stats diagnostics allocation-stats tt-write-stats tt-trace \
  threat-profile-cross-side search-pass-rules search-updates king-features; do
  run -p rshogi-usi --all-targets --features "${feature}"
  run -p rshogi-core --all-targets --features "${feature}"
done

# 探索係数を焼き込む feature は、値のファイルを check が渡す。
run -p rshogi-usi --all-targets --features fixed-search-params
run -p rshogi-core --all-targets --features fixed-search-params

# mode sentinel を使わない atomic 構成の cfg 境界。
run -p rshogi-core --all-targets --no-default-features --features nnue-progress-diff

# 固定 edition と opt-in feature の組み合わせ、および tools 経由の有効化。
# use-lazy-evaluate の layerstack-arch 経路は既定 edition (edition-universal) では有効にならないため、
# layerstack-arch を含む固定 edition と組み合わせて検査する。
run -p rshogi-usi --all-targets --no-default-features \
  --features edition-layerstacks-halfka_hm_merged-1536x15x32-none,prepacked-nnue
run -p rshogi-usi --all-targets --no-default-features \
  --features edition-layerstacks-halfka_hm_merged-1536x15x32-none,use-lazy-evaluate
run -p rshogi-usi --all-targets --no-default-features \
  --features edition-layerstacks-dense-concat-halfka_hm_merged-768x16x64-threat256,threat-refresh
run -p rshogi-usi --all-targets --no-default-features \
  --features edition-layerstacks-dense-concat-halfka_hm_merged-1536x16x64-threat512,king-features
run -p rshogi-core --all-targets --features search-tree-sample
run -p rshogi-usi --all-targets --features search-tree-sample
# tools の opt-in feature は重なる cfg を持たないので 1 構成にまとめる。
# search-tree-sample を有効にした tools は CI の clippy と test が検査する。
run -p tools --all-targets --features prepacked-nnue,diagnostics
# tools の単一構成 build。HalfKX だけの構成では静的 LayerStacks の診断ツールを外して build する。
run -p tools --all-targets --no-default-features --features rshogi-core/edition-halfkp-crelu
run -p tools --all-targets --no-default-features \
  --features rshogi-core/edition-layerstacks-halfka_hm_merged-1536x15x32-none,layerstack-arch,layerstacks-1536x15x32,ft-halfka_hm_merged
# tools の edition は rshogi-usi と別に feature を転送するので、FT の種類ごとに 1 つ検査する。
for ft in halfka_hm_merged halfka_merged; do
  run -p tools --all-targets --no-default-features \
    --features "edition-layerstacks-dense-concat-${ft}-1024x16x64-threat512_compact_direct"
done

# rshogi-usi にだけある opt-in feature。
run -p rshogi-usi --all-targets --features mimalloc

# rshogi-usi / rshogi-core の check は大半が 1 crate の型検査で、1 構成の中ではほとんど並列に進まない。
# cargo は target directory を排他するので、同時に走らせる数だけ target directory を分ける。
for ((worker = 0; worker < jobs; worker++)); do
  dir=${target_dir}
  if [ "${jobs}" -gt 1 ]; then
    dir=${target_dir}/check-${worker}
  fi
  for ((i = worker; i < ${#engine_configs[@]}; i += jobs)); do
    check "${dir}" "engine-${i}" "${engine_configs[i]}"
  done &
done
wait
for i in "${!tools_configs[@]}"; do
  check "${target_dir}" "tools-${i}" "${tools_configs[i]}"
done

failed=()
for i in "${!engine_configs[@]}"; do
  [ -e "${work_dir}/engine-${i}.ok" ] || failed+=("${engine_configs[i]}")
done
for i in "${!tools_configs[@]}"; do
  [ -e "${work_dir}/tools-${i}.ok" ] || failed+=("${tools_configs[i]}")
done
if [ ${#failed[@]} -ne 0 ]; then
  echo
  echo "失敗した構成 (${#failed[@]}):"
  printf '  cargo check %s\n' "${failed[@]}"
  exit 1
fi
echo "OK: 全 $((${#engine_configs[@]} + ${#tools_configs[@]})) 構成で cargo check が成功"
