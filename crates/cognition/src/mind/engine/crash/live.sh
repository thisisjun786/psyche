#!/bin/bash
# SPDX-License-Identifier: AGPL-3.0-only
# Run from the workspace root with a dedicated absolute CARGO_TARGET_DIR.
set -euo pipefail
mkdir -p "${CARGO_TARGET_DIR:?}"
dir=$(mktemp -d "$CARGO_TARGET_DIR/live.XXXXXX")
if [[ ${1:-} == --joint ]]; then
    PSYCHE_JOINT_PROPOSALS="$dir/proposals" cargo test --locked -p psys-cognition --lib \
        mind::engine::crash::joint::joint_proposals -- --exact
fi
cargo build --locked -p psys-cognition -p psys-runtime -p psys-ledger-pg -p psys-recall-pg --message-format=json > "$dir/build"
python3 - "$dir" "$(dirname "$0")/live.rs" <<'PY'
import json, os, subprocess, sys
out, test = sys.argv[1:]
args = []
for line in open(out + '/build'):
    row = json.loads(line)
    name = row.get('target', {}).get('name')
    for path in row.get('filenames', []):
        args.extend(['-L', 'dependency=' + os.path.dirname(path)])
    if name in ('psys_cognition','psys_outlets','psys_runtime','psys_ledger_pg','serde_json','tokio','tokio_postgres','psys_recall_pg','deadpool_postgres'):
        for path in row.get('filenames', []):
            if path.endswith('.rlib'):
                args.extend(['--extern', name + '=' + path])
subprocess.run(['rustc', '--edition=2024', '-Dwarnings', *args, test, '-o', out + '/check'], check=True)
PY
cd "$dir"
# A disposable PostgreSQL 18 sidecar in the same job can supply the server.
if [[ ${1:-} == --joint && -n ${PSYCHE_JOINT_DB:-} ]]; then
    PG_TEST="$PSYCHE_JOINT_DB" exec ./check --joint
fi
export PGHOST="$dir" PGDATABASE=postgres PGUSER="$(id -un)"
export PG_TEST="host=$PGHOST dbname=$PGDATABASE user=$PGUSER"
initdb -D data -A trust --no-locale -E UTF8 >/dev/null
pg_ctl -D data -o "-k $PGHOST -h ''" -l log start
trap 'pg_ctl -D data -m fast stop' EXIT
./check "$@"
