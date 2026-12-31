#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Run on an allocated Docker host with a fresh output directory.
set -euo pipefail
[[ $# == 2 || $# == 3 ]] || { echo 'usage: run.sh DATA OUTPUT [file|postgres]' >&2; exit 2; }
backend=${3:-file}
case "$backend" in
    file) features= ;;
    postgres) features=postgres ;;
    *) exit 2 ;;
esac
root=$(cd "$(dirname "$0")/../.." && pwd)
data=$(cd "$1" && pwd)
mkdir "$2"
out=$(cd "$2" && pwd)
work=$(mktemp -d "$out/.build-XXXXXXXX")
name=moirai-db-pg-kit-${work##*-}
limits=(--cpus "${DB_CPUS:-4}" --memory "${DB_MEMORY:-1g}" --shm-size "${DB_SHM:-1g}")
user="$(id -u):$(id -g)"
db=
client=
builder=
cleanup(){
    for id in "$client" "$db" "$builder"; do
        if [[ -n $id ]]; then docker rm -fv "$id" >/dev/null; fi
    done
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' HUP INT TERM
mkdir "$work/socket"
chmod 777 "$work/socket"
mkfifo "$work/request" "$work/reply"
if [[ -n ${KIT_BINARY:-} ]]; then
    cp "$KIT_BINARY" "$work/ledger-kit"
else
    builder=$(docker create --name "$name-build" --cpus 2 --memory 4g --user "$user" \
        -v "$root:/source:ro" -v "$work:/work" -w /source/tests/ledger-kit \
        -e CARGO_TARGET_DIR=/work/target -e CARGO_HOME=/work/cargo -e FEATURES="$features" rust:1.100.1-bookworm \
        bash -ec 'cargo build --release --locked -j2 --features "$FEATURES" && cp /work/target/release/ledger-kit /work/')
    docker start -a "$builder"
    test "$(docker inspect -f '{{.State.ExitCode}}' "$builder")" = 0
fi
db=$(docker create --name "$name-server" "${limits[@]}" --network none \
    -e POSTGRES_HOST_AUTH_METHOD=trust -v "$work/socket:/socket" \
    pgvector/pgvector@sha256:a4ef0e037c156e06c65a59e5633ef42cb70bf7c4008a48b2d36ebad76aa34784 \
    -c listen_addresses= -c unix_socket_directories=/var/run/postgresql,/socket \
    -c "shared_buffers=${DB_BUFFERS:-256MB}" -c "work_mem=${DB_WORK:-16MB}" \
    -c "maintenance_work_mem=${DB_MAINTENANCE:-128MB}" \
    -c "max_parallel_workers=${DB_WORKERS:-2}" -c "max_parallel_workers_per_gather=${DB_WORKERS:-2}" -c jit=off)
start_db(){
    docker start "$db" >/dev/null
    docker exec "$db" bash -ec 'for ((i=0;i<600;i++)); do
        if [[ $(< /proc/1/comm) == postgres ]] && pg_isready -q -U postgres; then exit 0; fi
        sleep .1
    done; exit 1'
}
sql(){ docker exec -i "$db" psql -XqAt -U postgres -v ON_ERROR_STOP=1; }
start_db
docker inspect -f '{{.Id}} {{.HostConfig.NanoCpus}} {{.HostConfig.Memory}} {{.HostConfig.ShmSize}}' "$db" >"$out/settings"
sql >>"$out/settings" <<'SQL'
SHOW server_version;
SHOW shared_buffers;
SHOW work_mem;
SHOW maintenance_work_mem;
SHOW max_parallel_workers;
SHOW max_parallel_workers_per_gather;
SQL
client=$(docker create --name "$name-client" "${limits[@]}" --network none --user "$user" \
    -v "$work:/work" -v "$data:/data:ro" -v "$out:/out" \
    -e 'DATABASE_URL=host=/work/socket user=postgres dbname=postgres' \
    -e DATA=/data -e BACKEND="$backend" -e REQUEST=/work/request -e REPLY=/work/reply \
    rust:1.100.1-bookworm sleep infinity)
docker start "$client" >/dev/null
driver(){
    local seat="/work/$2.seat"
    if [[ $backend == postgres ]]; then seat="ledger-$2"; fi
    local options=()
    if [[ ${CHECK_H:-0} == 1 ]]; then options+=(-e CHECK_H=1); fi
    if [[ ${PREPARE_READS:-0} == 1 ]]; then options+=(-e "PREPARE_READS=/out/$1.requests.json"); fi
    docker exec "${options[@]}" -e SEAT="$seat" -e RESULT="/out/$1.json" "$client" /work/ledger-kit "$1"
}
phases=(initial rebuild writer server)
if [[ ${REDRAW:-0} == 1 ]]; then phases=(initial rebuild redraw redraw-rebuild derived derived-rebuild); fi
for phase in "${phases[@]}"; do
    echo "STEP $phase"
    if [[ $phase != initial ]]; then
        sql <<<'DROP SCHEMA psyche_atropos CASCADE'
    fi
    case $phase in
        initial|rebuild|redraw|redraw-rebuild|derived|derived-rebuild) driver "$phase" initial | tee "$out/$phase.log" ;;
        writer) driver writer writer | tee "$out/writer.log" ;;
        server)
            driver init server
            if [[ $backend == postgres ]]; then
                sql <<'SQL'
CREATE FUNCTION psyche_seat.pause_publish() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    -- Lease acquisition also deletes attempts but uses RETURNING.
    IF current_setting('application_name')='ledger-interrupt'
       AND current_query() NOT ILIKE '%RETURNING%' THEN
        PERFORM pg_sleep(120);
    END IF;
    RETURN OLD;
END $$;
CREATE TRIGGER pause_publish BEFORE DELETE ON psyche_seat.attempts
FOR EACH ROW EXECUTE FUNCTION psyche_seat.pause_publish();
SQL
            else
            sql <<'SQL'
CREATE FUNCTION psyche_atropos.pause_import() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('application_name')='ledger-interrupt' THEN
        PERFORM pg_sleep(120);
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER pause_import BEFORE UPDATE OF record,withdrawal ON psyche_atropos.marks
FOR EACH ROW EXECUTE FUNCTION psyche_atropos.pause_import();
SQL
            fi
            exec 3<>"$work/request" 4<>"$work/reply"
            driver server server >"$out/server.log" 2>&1 &
            pid=$!
            for ((i=1;i<=100;i++)); do
                until read -rt 1 action n <&3; do
                    kill -0 "$pid" 2>/dev/null || { tail "$out/server.log"; exit 1; }
                done
                [[ $action == kill && $n == "$i" ]]
                sql <<'SQL'
SET statement_timeout='30s';
DO $$ BEGIN
    LOOP
        PERFORM pg_stat_clear_snapshot();
        EXIT WHEN EXISTS (SELECT FROM pg_stat_activity WHERE application_name='ledger-interrupt'
            AND state='active' AND wait_event='PgSleep' AND xact_start IS NOT NULL);
        PERFORM pg_sleep(0.01);
    END LOOP;
END $$;
SQL
                since=$(date +%s.%N)
                docker kill --signal KILL "$db" >/dev/null
                [[ $(docker wait "$db") == 137 ]]
                # The daemon can publish die after both kill and wait have returned.
                for ((attempt=0;attempt<20;attempt++)); do
                    until_time=$(date +%s.%N)
                    docker events --since "$since" --until "$until_time" --filter "container=$db" \
                        --filter event=kill --filter event=die --filter event=stop --filter event=oom \
                        --format '{{.TimeNano}} {{.Actor.ID}} {{.Action}} {{index .Actor.Attributes "signal"}} {{index .Actor.Attributes "exitCode"}}' >"$work/events"
                    if awk '$3=="die" {d=1} END {exit !d}' "$work/events"; then break; fi
                    sleep .05
                done
                awk -v n="$i" -v s="$since" -v e="$until_time" '{print n,s,e,$0}' "$work/events" >>"$out/events.log"
                awk -v id="$db" 'NR==1 && $2==id && $3=="kill" && $4==9 {k=1}
                    NR==2 && $2==id && $3=="die" && $4==137 {d=1}
                    END {exit !(NR==2 && k && d)}' "$work/events"
                start_db
                echo "ready $i" >&4
            done
            wait "$pid" || { tail "$out/server.log"; exit 1; }
            read -rt 1 action n <&3
            [[ $action == done && $n == 100 ]]
            docker logs "$db" >"$out/postgres.log" 2>&1
            ;;
    esac
    case $phase in
        redraw|derived) ;;
        derived-rebuild) cmp "$out/derived.json" "$out/derived-rebuild.json" ;;
        redraw-rebuild) cmp "$out/redraw.json" "$out/redraw-rebuild.json" ;;
        *) cmp "$out/initial.json" "$out/$phase.json" ;;
    esac
done
if [[ ${REDRAW:-0} == 1 ]]; then
    echo 'DONE: baseline, direct and derived redraw each match their rebuild'
    exit 0
fi
test "$(awk '/^WRITER / {n++} END {print n}' "$out/writer.log")" = 100
test "$(awk '/^SERVER / {n++} END {print n}' "$out/server.log")" = 100
echo 'DONE: matching initial, rebuilt, writer and server answers'
