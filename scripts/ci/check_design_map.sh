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

cli=(cargo run --locked --quiet -p psys-harness --bin psyche-design-map --)
"${cli[@]}" check --dir "$root"
# A shallow checkout cannot tell whether a proof names a real commit, so ask its origin.
if [[ $(git -C "$root" rev-parse --is-shallow-repository 2>/dev/null) == true ]]; then
  # Only full SHAs of cards built in this repository, as in the native check.
  commits=$(python3 - "$root/.design-map/map.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as file:
    data = json.load(file)
here = [card for card in data["items"] if card["target_repo"] == data["project"]["repo"]]
print(*sorted({sha for card in here if len(sha := card.get("proof", {}).get("commit", "")) == 40}))
PY
  )
  if [[ -n $commits ]]; then
    git init --quiet --bare "$temp/commits"
    unconfirmed() {
      echo "Cannot confirm every proof commit of the design map at origin." >&2
      exit 1
    }
    # shellcheck disable=SC2086 # one argument for each commit
    git -C "$temp/commits" fetch --quiet --depth=1 --filter=tree:0 \
      "$(git -C "$root" remote get-url origin)" $commits || unconfirmed
    # Origin also serves trees and files by their SHA.
    for commit in $commits; do
      [[ $(git -C "$temp/commits" cat-file -t "$commit") == commit ]] || unconfirmed
    done
  fi
fi
doc="$temp/DESIGN-MAP.md"
if [[ $publish == true ]]; then
  doc=docs/DESIGN-MAP.md
fi
"${cli[@]}" doc --dir "$root" --doc "$doc"
"${cli[@]}" check --dir "$root" --check-doc --doc "$doc"
