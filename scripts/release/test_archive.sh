#!/usr/bin/env bash
# Start a finished archive the way a person or a product would, with nothing
# else installed. Usage: test_archive.sh ARCHIVE.tar.gz
set -euo pipefail
[[ $# == 1 && $1 == *.tar.gz ]] || { echo "usage: $0 <archive.tar.gz>" >&2; exit 2; }
archive=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
name=$(basename "$archive" .tar.gz)
# A socket path is short, so the temporary folder must be as well.
work=$(mktemp -d /tmp/psy.XXXXXX)
place="$work/a place"
psyche() { # HOME POSTGRES ARGS...
    env -i PATH=/usr/bin:/bin PSYCHE_HOME="$1" PSYCHE_SEAT_POSTGRES="$2" "$place/psyche" "${@:3}"
}
finish() {
    local result=$?
    trap - EXIT
    if [[ -x $place/psyche ]]; then
        psyche "$work/one" managed stop >/dev/null || result=1
        psyche "$work/two" managed stop >/dev/null || result=1
    fi
    rm -rf "$work"
    exit "$result"
}
trap finish EXIT
fail() { echo "FAILED $*" >&2; exit 1; }
expect() { [[ $2 == "$3" ]] || fail "$1: expected '$3', got '$2'"; echo "ok $1"; }

tar -xzf "$archive" -C "$work"
cp "${archive%.tar.gz}.sha256" "$work/sums"
ln -s "$archive" "$work/$name.tar.gz"
(cd "$work" && python3 -I - sums) <<'PY'
import hashlib, sys
from pathlib import Path

lines = Path(sys.argv[1]).read_text().splitlines()
assert len(lines) == 2, lines
for line in lines:
    expected, path = line.split("  ")
    assert hashlib.sha256(Path(path).read_bytes()).hexdigest() == expected, path
PY
echo "ok published checksums"

# Anything that is not part of the operating system has to be in the archive.
for program in psyche psyche-worker psyche-terminal; do
    if [[ $(uname -s) == Darwin ]]; then
        needed=$(otool -L "$work/$name/$program" | awk 'NR > 1 {print $1}' | grep -vE '^(/usr/lib|/System/Library)/' || true)
    else
        needed=$(readelf -d "$work/$name/$program" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' |
            grep -vE '^(lib(c|m|dl|rt|pthread|gcc_s|stdc\+\+)\.so\.[0-9]+|ld-linux-.*)$' || true)
    fi
    [[ -z $needed ]] || fail "$program needs $needed"
done
echo "ok only system libraries"
if [[ $(uname -s) == Linux ]]; then
    echo "needs $(readelf --version-info "$work/$name/psyche" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1) or newer"
fi

# The folder can be renamed, moved and have a space in its path.
mv "$work/$name" "$place"
version=$(psyche "$work/one" managed --version)
[[ $version == "psyche "* ]] || fail "version: $version"
"$place/psyche-terminal" --help >/dev/null
expect "managed start" "$(psyche "$work/one" managed start)" $'database ready\ncore ready'
expect "managed status" "$(psyche "$work/one" managed status)" "database ready"
expect "the shipped PostgreSQL" \
    "$("$place/postgres/bin/psql" -XAt -h "$work/one/postgres/run" -U psyche psyche -c 'SELECT max(version) > 0 FROM psyche_seat.migrations')" t

# A server that somebody else runs. Psyche uses it and never stops it.
psyche "$work/two" managed start >/dev/null
"$place/postgres/bin/createdb" -h "$work/two/postgres/run" -U psyche elsewhere
external="host=$work/two/postgres/run user=psyche dbname=elsewhere"
expect "external start" "$(psyche "$work/three" "$external" start)" $'external database ready\ncore ready'
expect "external stop" "$(psyche "$work/three" "$external" stop)" "external database left running"
expect "external status" "$(psyche "$work/three" "$external" status)" "external database ready"
[[ ! -e $work/three/postgres ]] || fail "an external server also started the managed one"

expect "managed stop" "$(psyche "$work/one" managed stop)" "database stopped"
plain() { env -i PATH=/usr/bin:/bin PSYCHE_HOME="$work/one" "$place/psyche" "$@"; }
expect "start without a setting" "$(plain start)" $'database ready\ncore ready'
expect "stop without a setting" "$(plain stop)" "database stopped"
if stopped=$(psyche "$work/one" managed status); then fail "status succeeds without a database"; fi
expect "stopped status" "$stopped" "database stopped"
