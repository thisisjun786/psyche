#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Rehearse the historical store split on a private PostgreSQL 18 cluster.
set -euo pipefail
store=$(cd "$(dirname "$0")/../postgres" && pwd)
container=$(docker run --rm -d --network none -v "$store:/store:ro" \
    -e POSTGRES_HOST_AUTH_METHOD=trust pgvector/pgvector@sha256:a4ef0e037c156e06c65a59e5633ef42cb70bf7c4008a48b2d36ebad76aa34784)
trap 'docker stop "$container" >/dev/null' EXIT

docker exec -i "$container" bash -seu -o pipefail <<'BASH'
export PGUSER=postgres PGDATABASE=previous
# Wait for the final server, after the entrypoint has finished initialization.
timeout 60 bash -c 'until pg_isready -q -h 127.0.0.1 -d postgres; do sleep 1; done'
createdb previous
POSTGRES_DB=previous POSTGRES_USER=postgres STORE_APP_PASSWORD="$(cat /proc/sys/kernel/random/uuid)" \
    sh /store/initdb/10-original-store.sh >/dev/null
# Retired roles are referenced by early grants. Keep extension objects
# outside the transient work schema selected by those migrations.
psql -Xq -v ON_ERROR_STOP=1 -c 'CREATE ROLE honcho; CREATE ROLE lina_refiner; CREATE EXTENSION btree_gist;'
migrations=(/store/migrations/*.sql)
[[ ${migrations[-1]} == /store/migrations/0461_* ]] || {
    echo "Add a populated rehearsal for the latest migration" >&2
    exit 1
}
for sql in "${migrations[@]}"; do
    [[ $sql < /store/migrations/0461_ ]] || break
    printf 'BEGIN;\n\\i %s\nCOMMIT;\n' "$sql"
done | psql -Xq -v ON_ERROR_STOP=1 >/dev/null

# Use the same table mapping as a product comparing the two backups.
source_table=$(awk '$1 == "table" && $3 == "memory.tastes" {print $2}' /store/renames.tsv)
[[ $source_table =~ ^[a-z_]+[.][a-z_]+$ ]]
psql -Xq -v ON_ERROR_STOP=1 <<SQL
INSERT INTO $source_table(agent_id,target_kind,label,label_hash,valence,strength,status,origin)
VALUES ('pilot','topic','tea',sha256('tea'),'like',0.6,'candidate','exposure');
SQL
createdb --template previous upgraded
psql -Xq -d upgraded -v ON_ERROR_STOP=1 -1 -f /store/migrations/0461_cognition_owns_affection.sql >/dev/null
before=$(psql -XAt -v ON_ERROR_STOP=1 -c "SELECT to_jsonb(t) || jsonb_build_object('holder','owner') FROM $source_table t")
after=$(psql -XAt -d upgraded -v ON_ERROR_STOP=1 -c 'SELECT to_jsonb(t) FROM memory.tastes t')
[[ -n $before && $before == "$after" ]] || { echo "Preference changed during upgrade" >&2; exit 1; }
echo "PostgreSQL 0460 -> 0461 preserved the complete preference row."
BASH
