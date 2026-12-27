#!/usr/bin/env bash
# Validate the source on every run. Only the main publisher updates the checkout.
set -euo pipefail
kit="$RUNNER_TEMP/design-map"
git init -q "$kit"
git -C "$kit" fetch --depth 1 https://github.com/thisisjun786/design-map.git 2a935767973ed2a197b73e2ef9b2da1b78d09f30
git -C "$kit" checkout -q --detach FETCH_HEAD

cli="$kit/bin/design-map.mjs"
node "$cli" check --dir .
doc="$RUNNER_TEMP/DESIGN-MAP.md"
if [[ ${1:-} == --write-doc ]]; then
  doc=docs/DESIGN-MAP.md
fi
node "$cli" build --dir . --out "$RUNNER_TEMP/viewer" --write-doc --doc "$doc"
node "$cli" check --dir . --check-doc --doc "$doc"
