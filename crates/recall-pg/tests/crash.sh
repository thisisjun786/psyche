#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Build once with cargo build -p psys-recall-pg --example crash.
# With DATABASE_URL tunneled to the dedicated postgres DB, run
# bash crates/recall-pg/tests/crash.sh CHUNK. Omit the chunk for all 100.
set -euo pipefail

: "${DATABASE_URL:?set the local tunnel URL}"
root=$(cd "$(dirname "$0")/../../.." && pwd)
driver=${CRASH_BIN:-${CARGO_TARGET_DIR:-$root/target}/debug/examples/crash}
[[ -x $driver ]] || { echo "Missing binary $driver" >&2; exit 1; }
case ${1-all} in
    all) first=1; last=100 ;;
    [1-9]|10) last=$((10 * $1)); first=$((last - 9)) ;;
    *) echo "Usage: bash $0 [1..10]" >&2; exit 2 ;;
esac

: "${CRASH_HOST:?set the SSH host running the disposable cluster}"
: "${CRASH_CONTAINER:?set the name of the dedicated disposable container}"
container=$CRASH_CONTAINER
[[ $container =~ ^moirai-view-crash-[a-zA-Z0-9_-]+$ ]] || exit 2
remote() {
    if [[ $CRASH_HOST == local ]]; then
        bash -c "$1"
    else
        ssh -o BatchMode=yes -o ConnectTimeout=5 "$CRASH_HOST" "$@"
    fi
}
container=$(remote "docker inspect --type container --format '{{.Id}}' $container")
[[ $container =~ ^[a-f0-9]{64}$ ]] || exit 1
sql() {
    remote "docker exec -i $container psql -XqAt -v ON_ERROR_STOP=1 -U postgres -d postgres"
}

CRASH_CLUSTER=$(sql <<<"SELECT system_identifier FROM pg_control_system()")
[[ $CRASH_CLUSTER =~ ^[0-9]+$ ]] || exit 1
export CRASH_CLUSTER
if (( first == 1 )); then
    "$driver" init 1
else
    "$driver" check "$first"
fi

writer=
cleanup() {
    if [[ -n $writer ]]; then
        kill -KILL "$writer" 2>/dev/null || true
        wait "$writer" 2>/dev/null || true
    fi
    sql <<'SQL'
DROP TRIGGER IF EXISTS w2_pause ON psyche_atropos.marks;
DROP FUNCTION IF EXISTS psyche_atropos.w2_pause();
SQL
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# The first apply commits normally. Only the second mark update in this
# particular writer stops, after the line, claims and falls have been written.
sql <<'SQL'
CREATE OR REPLACE FUNCTION psyche_atropos.w2_pause() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.record % 6 = 0 AND NEW.record > 0
       AND current_setting('application_name') = 'w2-' || (NEW.record / 6)::text THEN
        PERFORM pg_sleep(120);
    END IF;
    RETURN NEW;
END;
$$;
CREATE OR REPLACE TRIGGER w2_pause BEFORE UPDATE OF record, withdrawal ON psyche_atropos.marks
FOR EACH ROW EXECUTE FUNCTION psyche_atropos.w2_pause();
SQL

for ((cycle=first; cycle<=last; cycle++)); do
    echo "cycle=$cycle/100 chunk=$(((cycle - 1) / 10 + 1))"
    "$driver" write "$cycle" &
    writer=$!
    # Observe the actual backend wait. A slow or failed apply cannot count as a kill.
    sql <<SQL
SET statement_timeout = '30s';
DO \$\$
BEGIN
    LOOP
        PERFORM pg_stat_clear_snapshot();
        EXIT WHEN EXISTS (
            SELECT FROM pg_stat_activity
            WHERE application_name = 'w2-$cycle' AND state = 'active'
              AND wait_event = 'PgSleep' AND xact_start IS NOT NULL
        );
        PERFORM pg_sleep(0.02);
    END LOOP;
END;
\$\$;
SQL
    kill -KILL "$writer"
    status=0
    wait "$writer" 2>/dev/null || status=$?
    writer=
    [[ $status == 137 ]] || { echo "writer exit=$status" >&2; exit 1; }

    # Recheck the transaction immediately before killing PostgreSQL. Start the
    # same container and wait for SQL on its recovered data directory.
    remote "sh -se -- $container $cycle" <<'SH'
container=$1
query() {
    docker exec "$container" psql -XqAt -v ON_ERROR_STOP=1 -U postgres -d postgres -c "$1"
}
active=$(query "SELECT count(*) FROM pg_stat_activity WHERE application_name='w2-$2'
                AND state='active' AND wait_event='PgSleep' AND xact_start IS NOT NULL")
[ "$active" = 1 ] || { echo "apply left the trigger before server kill" >&2; exit 1; }
since=$(date +%s.%N)
docker kill --signal KILL "$container"
docker start "$container"
attempt=0
until query 'SELECT 1' >/dev/null 2>&1; do
    attempt=$((attempt + 1))
    [ "$attempt" -lt 150 ] || { echo "recovery timeout" >&2; exit 1; }
    sleep 0.2
done
events=$(docker events --since "$since" --until "$(date +%s.%N)" \
    --filter "container=$container" --filter event=kill --filter event=stop --filter event=die --filter event=oom \
    --format '{{.Action}} {{or .Actor.Attributes.signal .Actor.Attributes.exitCode}}')
[ "$events" = "kill 9
die 137" ] || { echo "unexpected Docker events: $events" >&2; exit 1; }
echo "verified cycle=$2 kill=9 die=137"
SH
    "$driver" recover "$cycle"
    if (( cycle % 10 == 0 )); then
        echo "PASS cycles=$((cycle - 9))..$cycle batches=$((2 * cycle))"
    fi
done
