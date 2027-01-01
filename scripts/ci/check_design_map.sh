#!/usr/bin/env bash
# Validate the source on every run. Only the main publisher updates the checkout.
set -euo pipefail

usage() {
  echo "Usage: bash scripts/ci/check_design_map.sh [--root DIR | --repo DIR] [--write-doc]" >&2
  exit 2
}

root=.
publish=false
while (( $# )); do
  case "$1" in
    --root|--repo)
      [[ -n ${2:-} && $2 != -* ]] || usage
      root=$2
      shift 2 ;;
    --write-doc) publish=true; shift ;;
    *) usage ;;
  esac
done

temp=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/design-map.XXXXXXXX")
trap 'rm -rf "$temp"' EXIT

cli=(cargo run --locked --quiet -p psys-method --bin psyche-design-map --)
"${cli[@]}" check --dir "$root"
# A shallow checkout cannot tell whether a proof names a real commit, so ask its origin.
if [[ $(git -C "$root" rev-parse --is-shallow-repository 2>/dev/null) == true ]]; then
  commits=$(grep -oE '"commit": *"[0-9a-f]{40}"' "$root/.design-map/map.json" | grep -oE '[0-9a-f]{40}' | sort -u || true)
  if [[ -n $commits ]]; then
    git init --quiet --bare "$temp/commits"
    # shellcheck disable=SC2086 # one argument for each commit
    git -C "$temp/commits" fetch --quiet --depth=1 --filter=tree:0 \
      "$(git -C "$root" remote get-url origin)" $commits || {
      echo "Cannot confirm every proof commit of the design map at origin." >&2
      exit 1
    }
  fi
fi
doc="$temp/DESIGN-MAP.md"
if [[ $publish == true ]]; then
  doc=docs/DESIGN-MAP.md
fi
"${cli[@]}" doc --dir "$root" --doc "$doc"
"${cli[@]}" check --dir "$root" --check-doc --doc "$doc"
