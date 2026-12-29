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

cli=(cargo run --locked --quiet -p psyche-method --bin psyche-design-map --)
"${cli[@]}" check --dir "$root"
doc="$temp/DESIGN-MAP.md"
if [[ $publish == true ]]; then
  doc=docs/DESIGN-MAP.md
fi
"${cli[@]}" doc --dir "$root" --doc "$doc"
"${cli[@]}" check --dir "$root" --check-doc --doc "$doc"
