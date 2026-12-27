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
kit="$temp/kit"
git init -q "$kit"
git -C "$kit" fetch --depth 1 https://github.com/thisisjun786/design-map.git 2a935767973ed2a197b73e2ef9b2da1b78d09f30
git -C "$kit" checkout -q --detach FETCH_HEAD

cli="$kit/bin/design-map.mjs"
node "$cli" check --dir "$root"
doc="$temp/DESIGN-MAP.md"
if [[ $publish == true ]]; then
  doc=docs/DESIGN-MAP.md
fi
node "$cli" build --dir "$root" --out "$temp/viewer" --write-doc --doc "$doc"
node "$cli" check --dir "$root" --check-doc --doc "$doc"
