#!/bin/bash
# Exercise only the shipped clients and server, even on a developer's machine.
if [[ $0 != storage-postgres-test ]]; then
    exec /usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin /bin/bash -c \
        'script=$1; shift; source "$script"' storage-postgres-test "$0" "$@"
fi
set -euo pipefail
umask 077

exec 4>&2
reported=0
fail() { reported=1; echo "FAILED $*" >&4; exit 1; }
ok() { echo "ok $*"; }
[[ $# == 1 && $1 == *.tar.gz ]] || fail "usage: test.sh <archive.tar.gz>"
[[ $EUID != 0 ]] || fail "run as an ordinary user"
command -v python3 >/dev/null || fail "python3 is required to validate the archive and manifest"
archive=$1
[[ $archive == /* ]] || archive=$PWD/$archive
name=${archive##*/}
name=${name%.tar.gz}
work=$(mktemp -d /tmp/pgtest.XXXXXXXX) || fail "cannot create temporary folder"
server=
client=
tag=${work##*/}
data=$work/data
cleanup() {
    local result=$?
    trap - EXIT
    exec 2>&4
    trap '' HUP INT TERM
    set +e
    if (( result != 0 && !reported )); then
        echo "FAILED $step ($(tail -1 "$work/error"))" >&2
    fi
    if [[ -n $server ]]; then
        kill -CONT "$server" 2>/dev/null
        kill -QUIT "$server" 2>/dev/null
        wait "$server" 2>/dev/null
    fi
    if [[ -n $client ]]; then
        kill "$client" 2>/dev/null
        wait "$client" 2>/dev/null
    fi
    cd /
    ps -axww -o command= >"$work/processes" &&
        grep -F -e "$work/" -e "postgres: $tag:" "$work/processes" >&2
    if [[ $? != 1 || ! -s $work/processes ]]; then
        echo "FAILED could not verify all test processes exited, kept $work" >&2
        exit 1
    fi
    ok "no test processes left"
    rm -rf "$work" || fail "cannot remove $work"
    exit "$result"
}
step="archive paths"
trap cleanup EXIT
trap 'fail "interrupted"' HUP INT TERM
export HOME=$work TMPDIR=$work
cd "$work"
exec 2>"$work/error"
gzip -t "$archive"

# Inspect every member before extracting. Library links may point to siblings.
python3 -I - "$archive" "$name" <<'PY'
import sys, tarfile
from pathlib import PurePosixPath

archive, root = sys.argv[1:]
def inside(path):
    parts = PurePosixPath(path).parts
    return parts and parts[0] == root and ".." not in parts

with tarfile.open(archive, "r:gz") as package:
    for entry in package:
        if not inside(entry.name) or not (entry.isfile() or entry.isdir() or entry.islnk() or entry.issym()):
            sys.exit("unexpected member " + entry.name)
        if entry.issym() and (PurePosixPath(entry.linkname).is_absolute() or
                             ".." in PurePosixPath(entry.linkname).parts or len(PurePosixPath(entry.name).parts) == 1):
            sys.exit("unsafe symlink " + entry.name)
        if entry.islnk() and not inside(entry.linkname):
            sys.exit("unsafe hard link " + entry.name)
    package.extractall("unpacked")
PY
root=$work/unpacked/$name
bin=$root/bin
[[ -d $root ]] || fail "missing top folder $name"
ok "one top folder matching $name, paths contained"
for license in LICENSE LICENSES/PostgreSQL.txt LICENSES/pgvector.txt LICENSES/Snowball-BSD-3-Clause.txt PostgreSQL-parts.txt; do
    file=$root/licenses/$license
    [[ -f $file && -s $file ]] || fail "missing or empty licence $license"
    ok "$license licence"
done
step="manifest.json and postgres --version"
version=$("$bin/postgres" --version)
python3 -I - "$root/manifest.json" "$version" "$name" >vector_version <<'PY'
import json, sys
def invalid(value):
    sys.exit("invalid JSON constant " + value)
with open(sys.argv[1], encoding="utf-8") as f:
    manifest = json.load(f, parse_constant=invalid)
version = manifest["postgres_version"]
if not isinstance(version, str) or not version or sys.argv[2] != "postgres (PostgreSQL) " + version:
    sys.exit(f"manifest says {version!r}, binary says {sys.argv[2]}")
suffix = f"{version}-{manifest['package_revision']}-{manifest['target']}"
if sys.argv[3] not in (f"storage-postgres-{suffix}", f"storage-postgres-dev-{suffix}"):
    sys.exit(f"manifest says {suffix}, the archive is named {sys.argv[3]}")
print(manifest["pgvector_version"])
PY
ok "manifest.json matches $version and the archive name"
for tool in initdb pg_ctl psql pg_dump pg_dumpall pg_restore pg_isready pg_controldata \
            pg_resetwal pg_upgrade pg_checksums vacuumdb createdb; do
    step="$tool --version"
    [[ $("$bin/$tool" --version) == "$tool ${version#postgres }" ]] || fail "$step"
    # A libpq installed on this machine would hide that the package lacks its own.
    if [[ $(uname -s) == Linux ]] && ldd "$bin/$tool" | grep -F libpq.so | grep -vF "$root/" >&2; then
        fail "$step (uses a libpq from outside the package)"
    fi
done
ok "every shipped tool starts"

case $(uname -s) in
    Darwin) types=en_US.UTF-8 ;;
    Linux) types=C.UTF-8 ;;
    *) fail "unsupported operating system" ;;
esac
step="initdb"
export LC_ALL=$types
"$bin/initdb" -D "$data" -U keeper --auth-local=trust --auth-host=reject \
    -E UTF8 --lc-collate=C --lc-ctype="$types" --data-checksums >/dev/null
export PGHOST=$work PGUSER=keeper PGDATABASE=postgres PGCONNECT_TIMEOUT=5
options=(-D "$data" -k "$work" -c listen_addresses= -c "cluster_name=$tag")
sql() { "$bin/psql" -XqAt -v ON_ERROR_STOP=1 -v VERBOSITY=terse -c "$1" "${@:2}"; }
expect() {
    local actual
    actual=$(sql "$1" "${@:3}")
    [[ $actual == "$2" ]] || fail "$step (expected '$2', got '$actual')"
}
start() {
    local until_time=$((SECONDS + 30))
    "$bin/postgres" "${options[@]}" >server.log 2>&1 </dev/null &
    server=$!
    # A crash leaves the old pid file in place until recovery starts.
    until [[ -s $data/postmaster.pid ]] && awk -v pid="$server" '
        NR == 1 { current = ($1 == pid) }
        NR == 8 { ready = ($1 == "ready") }
        END { exit !(current && ready) }' "$data/postmaster.pid"; do
        if ! kill -0 "$server" 2>/dev/null || (( SECONDS >= until_time )); then
            fail "$step (server did not start, $(tail -1 server.log))"
        fi
        sleep 0.05
    done
    PGPORT=$(awk 'NR==4 { print $1 }' "$data/postmaster.pid")
    export PGPORT
}
stop() {
    "$bin/pg_ctl" -D "$data" -m fast -w -t 30 stop >/dev/null
    wait "$server"
    server=
}
start
expect "SELECT datcollate, datctype, current_setting('server_encoding'),
               current_setting('data_checksums')
        FROM pg_database WHERE datname=current_database()" "C|$types|UTF8|on"
expect "SELECT DISTINCT type, auth_method, error FROM pg_hba_file_rules ORDER BY type" $'host|reject|\nlocal|trust|'
ok "initdb UTF8, C collation, $types character type, checksums on, local trust, host reject"

if [[ $(uname -s) == Linux ]]; then
    step="TCP listeners (/proc fds and tcp/tcp6)"
    python3 -I - "$server" <<'PY'
import os, sys
from pathlib import Path

proc = Path("/proc") / sys.argv[1]
sockets = {os.readlink(fd) for fd in (proc / "fd").iterdir()}
if not any(s.startswith("socket:[") for s in sockets):
    sys.exit("could not see the server socket")
for table in ("tcp", "tcp6"):
    path = proc / "net" / table
    if table == "tcp6" and not path.exists() and not Path("/proc/net/tcp6").exists():
        continue
    with path.open() as rows:
        if "inode" not in next(rows):
            sys.exit("cannot read " + table)
        for row in rows:
            fields = row.split()
            if fields[3] == "0A" and f"socket:[{fields[9]}]" in sockets:
                sys.exit(f"{table} listening on port {int(fields[1].split(':')[1], 16)}")
PY
else
    step="TCP listeners (lsof)"
    lsof -nP -p "$server" >sockets
    grep -F ".s.PGSQL.$PGPORT" sockets >/dev/null || fail "$step (cannot see Unix socket)"
    if grep -F '(LISTEN)' sockets >/dev/null; then fail "$step (found a listener)"; fi
fi
expect "SHOW listen_addresses" ""
ok "no $step, listen_addresses empty"

for ext in vector pg_trgm btree_gin btree_gist; do
    step="CREATE EXTENSION $ext"
    sql "$step"
    ok "$step"
done
step="installed vector version and manifest.json"
expect "SELECT extversion FROM pg_extension WHERE extname='vector'" "$(<vector_version)"
ok "$step"
step="vector distance and HNSW index"
sql "CREATE TABLE memories (owner text PRIMARY KEY, embedding vector(2));
     INSERT INTO memories VALUES ('reader','[3,4]'), ('keeper','[6,8]');
     CREATE INDEX nearest ON memories USING hnsw (embedding vector_l2_ops)"
nearest="SELECT owner, embedding <-> '[0,0]' FROM memories ORDER BY embedding <-> '[0,0]' LIMIT 1"
plan=$(sql "SET enable_seqscan=off; EXPLAIN $nearest")
[[ $plan == *"Index Scan using nearest"* ]] || fail "$step (index not used)"
expect "SET enable_seqscan=off; $nearest" 'reader|5'
ok "$step"
step="Korean trigrams, similarity and word character"
expect "SELECT cardinality(show_trgm('한국어 기억')) > 0,
               similarity('한국어 기억', '한국어 문장') > 0, '한' ~ '\w'" 't|t|t'
ok "$step"

step="row level security"
sql "CREATE ROLE reader LOGIN;
     GRANT SELECT ON memories TO reader;
     ALTER TABLE memories ENABLE ROW LEVEL SECURITY;
     CREATE POLICY own ON memories USING (owner=current_user)"
rows="SELECT owner, embedding FROM memories ORDER BY owner"
all_rows=$'keeper|[6,8]\nreader|[3,4]'
expect "$rows" "$all_rows"
expect "$rows" 'reader|[3,4]' -U reader
ok "$step (reader sees only its row)"

step="session advisory lock"
mkfifo input
"$bin/psql" -XAt -v ON_ERROR_STOP=1 <input >listener 2>&1 &
client=$!
exec 3>input
printf '%s\n' 'LISTEN store_event;' 'SELECT pg_advisory_lock(42);' '\echo ready' >&3
deadline=$((SECONDS + 10))
until grep -qx ready listener; do
    if (( SECONDS >= deadline )) || ! kill -0 "$client"; then fail "$step (listener not ready)"; fi
    sleep 0.05
done
expect "SELECT pg_try_advisory_lock(42)" f
ok "$step refused to second connection"
step="LISTEN and NOTIFY"
sql "NOTIFY store_event, 'delivered'"
# psql reports pending notifications after the next query.
echo 'SELECT 1;' >&3
exec 3>&-
wait "$client"
client=
grep -F 'Asynchronous notification "store_event" with payload "delivered"' listener >/dev/null ||
    fail "$step (notification not received)"
ok "$step"

step="rows after clean restart"
stop
start
expect "$rows" "$all_rows"
ok "$step"

step="crash during a write"
sql "CREATE TABLE commits (n int PRIMARY KEY)"
# Many more commits than the writer can finish before the kill.
awk 'BEGIN { for (n = 1; n <= 200000; n++) printf "INSERT INTO commits VALUES (%d) RETURNING n;\n", n }' >writes
"$bin/psql" -XqAt -v ON_ERROR_STOP=1 <writes >confirmed 2>writer.log &
client=$!
deadline=$((SECONDS + 15))
until [[ $(wc -l <confirmed) -ge 32 ]]; do
    if (( SECONDS >= deadline )) || ! kill -0 "$client"; then fail "$step (missing confirmations)"; fi
    sleep 0.05
done
kill -STOP "$server"
workers=$(pgrep -P "$server" | paste -sd, -)
IFS=, read -ra children <<<"$workers"
kill -KILL "$server" "${children[@]}"
wait "$server" 2>/dev/null || [[ $? == 137 ]]
server=
if wait "$client"; then fail "$step (writer finished)"; fi
client=
# A new server refuses the folder while an old worker still holds the shared memory.
deadline=$((SECONDS + 15))
while ps -o stat= -p "$workers" | grep -v '^Z' >/dev/null; do
    (( SECONDS < deadline )) || fail "$step (killed workers still running)"
    sleep 0.05
done
awk 'NR != $1 {exit 1}' confirmed || fail "$step (confirmations out of order)"
last=$(($(wc -l <confirmed)))
ok "$step ($last commits confirmed)"
step="confirmed commits after SIGKILL"
start
sql "SELECT n FROM commits ORDER BY n" >recovered
head -n "$last" recovered | cmp -s - confirmed || fail "$step (a confirmed row is lost)"
# The last commit may have reached the disk before its confirmation reached the writer.
(( $(wc -l <recovered) <= last + 1 )) || fail "$step (rows that were never sent)"
ok "$step"

step="second start on the same data folder"
"$bin/postgres" "${options[@]}" >duplicate.log 2>&1 </dev/null &
client=$!
deadline=$((SECONDS + 10))
while kill -0 "$client" 2>/dev/null; do
    (( SECONDS < deadline )) || fail "$step (second server still running)"
    sleep 0.05
done
if wait "$client"; then fail "$step (succeeded)"; fi
client=
grep -F 'lock file "postmaster.pid" already exists' duplicate.log >/dev/null ||
    fail "$step ($(tail -1 duplicate.log))"
[[ $(head -1 "$data/postmaster.pid") == "$server" ]] || fail "$step (original PID changed)"
expect "SELECT 1" 1
ok "$step refused, original still answers"

step="start after a move to a path with a space"
stop
mv "$root" "moved here"
bin="$work/moved here/bin"
start
expect "$rows" "$all_rows"
ok "$step"

step="pg_dump and pg_restore into a fresh database"
"$bin/pg_dump" -Fc -f backup postgres
"$bin/createdb" restored
"$bin/pg_restore" --exit-on-error -d restored backup
for database in postgres restored; do
    sql "$rows; SELECT n FROM commits ORDER BY n" -d "$database" >"$database.rows"
done
cmp -s postgres.rows restored.rows || fail "$step (rows differ)"
expect "SELECT current_database()" restored -d restored
expect "$rows" 'reader|[3,4]' -U reader -d restored
expect "SELECT indexname FROM pg_indexes WHERE indexname='nearest'" nearest -d restored
ok "$step (identical rows, row security and index kept)"
step="final stop"
stop
