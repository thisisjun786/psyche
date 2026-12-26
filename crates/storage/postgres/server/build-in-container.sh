#!/usr/bin/env bash
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=versions.env
source "$here/versions.env"
case "${1:-}:$#" in
    linux-x86_64:2) image=$LINUX_X86_64_IMAGE ;;
    linux-arm64:2) image=$LINUX_ARM64_IMAGE ;;
    *) echo "usage: $0 <linux-x86_64|linux-arm64> <out-dir>" >&2; exit 1 ;;
esac
mkdir -p "$2"
out=$(cd "$2" && pwd -P)
export PG_VERSION PG_SHA256 PGVECTOR_VERSION PGVECTOR_SHA256 PACKAGE_REVISION
exec docker run --rm --name "pgship-build-$$-$RANDOM" \
    -v "$(cd "$here/../../../.." && pwd -P):/src:ro" \
    -v "$out:/out" -e HOME=/tmp -e PGSHIP_WORKDIR=/tmp/pgship -e SOURCE_DATE_EPOCH -e CARGO_BUILD_JOBS \
    -e PG_VERSION -e PG_SHA256 -e PGVECTOR_VERSION -e PGVECTOR_SHA256 -e PACKAGE_REVISION \
    "$image" bash -ec '
        dnf -qy --disablerepo="*" --enablerepo=baseos,appstream install \
            bison flex perl-Data-Dumper perl-Time-HiRes
        exec setpriv --reuid "$1" --regid "$2" --clear-groups \
            bash /src/crates/storage/postgres/server/build.sh "$3" /out
    ' bash "$(id -u)" "$(id -g)" "$1"
