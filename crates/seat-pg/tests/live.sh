#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# The Rust restart tests call back here to kill only this run's container.
set -euo pipefail
if [[ ${SEAT_DISPOSABLE_HOST:-} != 1 ]]; then
    echo 'set SEAT_DISPOSABLE_HOST=1 on a host where this script may create and kill its own container' >&2
    exit 1
fi
image=pgvector/pgvector@sha256:a4ef0e037c156e06c65a59e5633ef42cb70bf7c4008a48b2d36ebad76aa34784

check_server() {
    local state events
    state=$(docker inspect -f '{{.State.Running}} {{.State.OOMKilled}}' "$db") || return 1
    events=$(docker events --since "$SEAT_STARTED" --until "$(date +%s.%N)" \
        --filter "container=$db" --filter event=oom --format '{{.Action}}') || return 1
    if [[ $state != 'true false' || -n $events ]]; then
        echo "server failure running/oomKilled=$state oom_events=${events:-none}" >&2
        return 1
    fi
}

start_db() {
    docker start "$db" >/dev/null
    docker exec "$db" bash -ec '
        for ((i=0;i<1200;i++)); do
            if [[ $(< /proc/1/comm) == postgres ]] && pg_isready -q -U postgres -h /seat; then exit 0; fi
            sleep .05
        done
        exit 1'
}

if [[ ${1:-} == restart ]]; then
    : "${SEAT_RUN_DIR:?missing proof directory}"
    read -r db <"$SEAT_RUN_DIR/container"
    [[ $db =~ ^[a-f0-9]{64}$ && $PGHOST == "$SEAT_RUN_DIR/socket" ]]
    # Never target a caller-supplied server by name or port.
    read -r volume <"$SEAT_RUN_DIR/volume"
    verify_mounts() {
        docker inspect -f '{{.Config.Image}} {{range .Mounts}}{{if eq .Destination "/seat"}}{{.Source}}{{end}}{{end}} {{range .Mounts}}{{if eq .Destination "/var/lib/postgresql"}}{{.Name}}{{end}}{{end}}' "$db"
    }
    [[ $(verify_mounts) == "$image $PGHOST $volume" ]]
    since=$(date +%s.%N)
    docker kill --signal KILL "$db" >/dev/null
    [[ $(docker inspect -f '{{.State.ExitCode}} {{.State.OOMKilled}}' "$db") == '137 false' ]]
    until_time=$(date +%s.%N)
    docker events --since "$since" --until "$until_time" --filter "container=$db" \
        --filter event=kill --filter event=die --filter event=stop --filter event=oom \
        --format '{{.Actor.ID}} {{.Action}} {{index .Actor.Attributes "signal"}} {{index .Actor.Attributes "exitCode"}}' |
        awk -v id="$db" '
          NR==1 && $1==id && $2=="kill" && $3==9 {k=1}
          NR==2 && $1==id && $2=="die" && $3==137 {d=1}
          END {exit !(NR==2 && k && d)}'
    start_db
    echo 'server SIGKILL confirmed exit=137 restarted'
    exit 0
fi
[[ $# == 0 || ( $# == 1 && $1 == plans ) ]] || exit 2
cd "$(dirname "$0")/../../.."
work=$(mktemp -d /tmp/pg-seat.XXXXXXXX)
db=
volume=
cleanup() {
    local rc=$?
    trap - EXIT INT TERM HUP
    set +e
    if [[ -n $db ]]; then
        check_server || rc=1
        docker rm -fv "$db" >/dev/null || rc=1
        if docker inspect "$db" >/dev/null 2>&1; then rc=1; fi
    fi
    if [[ -n $volume ]]; then
        docker volume rm "$volume" >/dev/null || rc=1
        if docker volume inspect "$volume" >/dev/null 2>&1; then rc=1; fi
    fi
    rm -rf -- "$work" || rc=1
    [[ ! -e $work ]] || rc=1
    echo "live exit=$rc (including cleanup)"
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
export SEAT_RUN_DIR="$work" PGHOST="$work/socket" PGUSER=postgres PGDATABASE=postgres PGPORT=5432
unset PGPASSWORD PGPASSFILE SEAT_KIT_LONG
export CARGO_TARGET_DIR="$work/target" CARGO_BUILD_JOBS=6 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
mkdir -m 700 "$PGHOST"
# Only the invoking user can traverse the parent. The mounted socket directory
# must be writable by the database user inside the container.
chmod 777 "$PGHOST"
volume=$(docker volume create)
printf '%s\n' "$volume" >"$work/volume"
SEAT_STARTED=$(date +%s.%N)
export SEAT_STARTED
db=$(docker create --network none --memory 1g --cpus 4 --shm-size 1g \
    -e POSTGRES_HOST_AUTH_METHOD=trust -e PGDATA=/var/lib/postgresql/18/docker \
    -v "$volume:/var/lib/postgresql" -v "$PGHOST:/seat" "$image" \
    postgres -c listen_addresses= -c unix_socket_directories=/var/run/postgresql,/seat \
    -c shared_buffers=256MB -c work_mem=16MB -c maintenance_work_mem=128MB \
    -c max_parallel_workers_per_gather=2 -c fsync=on -c synchronous_commit=on -c full_page_writes=on)
printf '%s\n' "$db" >"$work/container"
start_db
unset SEAT_MIGRATION_CHILD SEAT_ERASE_CHILD
limits=$(docker inspect -f '{{.HostConfig.Memory}}|{{.HostConfig.NanoCpus}}|{{.HostConfig.ShmSize}}' "$db")
check=$(docker exec "$db" psql -XAtq -v ON_ERROR_STOP=1 -U postgres -c \
    "CREATE EXTENSION vector;
     SELECT current_setting('server_version_num')::int / 10000, extversion,
            current_setting('fsync'), current_setting('synchronous_commit'),
            current_setting('full_page_writes'), current_setting('shared_buffers'),
            current_setting('work_mem'), current_setting('maintenance_work_mem'),
            current_setting('max_parallel_workers_per_gather') FROM pg_extension WHERE extname='vector'")
echo "memory_bytes|nano_cpus|shm_bytes|PostgreSQL|vector|fsync|synchronous_commit|full_page_writes|shared_buffers|work_mem|maintenance_work_mem|max_parallel_workers_per_gather=$limits|$check"
[[ $limits == '1073741824|4000000000|1073741824' ]]
[[ $check == '18|1.0.0|on|on|on|256MB|16MB|128MB|2' ]]
check_server

run() {
    local label=$1 start=$SECONDS rc=0
    shift
    echo "starting $label"
    "$@" || rc=$?
    check_server || rc=1
    echo "$label exit=$rc seconds=$((SECONDS-start))"
    return "$rc"
}
if [[ ${1:-} == plans ]]; then
    run diagnostic cargo test --locked -p psyche-seat-pg --test measure -- --ignored --nocapture --test-threads=1
    exit 0
fi
run migrations cargo test --locked -p psyche-seat-pg --test migrations -- --ignored --nocapture
run selection cargo test --locked -p psyche-core --lib seat::selection::tests::local_journal_identity_and_kind_policy -- --exact --ignored
run cli-storage cargo test --locked -p psyche-core --test gateway_keys engine_setting_is_hidden_on_creation_and_reopen -- --exact --ignored
run cli-posts cargo test --locked -p psyche-core --test timeline posts_use_the_engine_storage_of_the_folder -- --exact --ignored
run erasure cargo test --locked -p psyche-seat-pg --test erase -- --ignored --nocapture --test-threads=1
run contracts cargo test --locked -p psyche-seat-pg --test conformance -- --ignored --nocapture --test-threads=1
run inputs cargo test --locked -p psyche-seat-pg --test inputs -- --ignored --nocapture --test-threads=1
run settings cargo test --locked -p psyche-seat-pg --test settings -- --ignored --nocapture --test-threads=1
run transactions cargo test --locked -p psyche-seat-pg --test transactions -- --ignored --nocapture --test-threads=1
run client-crashes cargo test --manifest-path tests/seat-kit/Cargo.toml --locked --features postgres --test postgres -- --nocapture --test-threads=1
run server-crashes cargo test --locked -p psyche-seat-pg --test server -- --ignored --nocapture --test-threads=1
run measurements cargo test --locked -p psyche-seat-pg --test measure -- --ignored --nocapture --test-threads=1
