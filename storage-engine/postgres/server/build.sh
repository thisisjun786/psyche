#!/usr/bin/env bash
set -euo pipefail
umask 022
export LC_ALL=C TZ=UTC SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-0}
here=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=versions.env
source "$here/versions.env"

die() { echo "$*" >&2; exit 1; }
[[ $# == 2 ]] || die "usage: $0 <linux-x86_64|linux-arm64|macos-arm64> <out-dir>"
target=$1
case "$target:$(uname -s):$(uname -m)" in
    linux-x86_64:Linux:x86_64|linux-arm64:Linux:aarch64)
        platform='"libc": "glibc 2.28"'
        hash=(sha256sum)
        ;;
    macos-arm64:Darwin:arm64)
        export MACOSX_DEPLOYMENT_TARGET
        # Leave space for the longer @loader_path install names.
        export LDFLAGS="-Wl,-headerpad_max_install_names"
        platform="\"minimum_macos\": \"$MACOSX_DEPLOYMENT_TARGET\""
        hash=(shasum -a 256)
        ;;
    *) die "Run on the requested target machine ($target)" ;;
esac
mkdir -p "$2"
out=$(cd "$2" && pwd -P)
# PGXS records the absolute build path. Containers can safely use a fixed one.
if [[ -n ${PGSHIP_WORKDIR:-} ]]; then
    mkdir "$PGSHIP_WORKDIR"
    work=$(cd "$PGSHIP_WORKDIR" && pwd -P)
else
    # PGXS cannot build below a path with a space, which TMPDIR may have.
    work=$(mktemp -d /tmp/pgship.XXXXXXXX)
fi
trap 'rm -rf "$work"' EXIT
cd "$work"

download() {
    local actual
    curl -fsSL --retry 3 "$1" -o "$2"
    actual=$("${hash[@]}" "$2")
    [[ ${actual%% *} == "$3" ]] || die "SHA256 mismatch for $2: expected $3, got ${actual%% *}"
}
download "https://ftp.postgresql.org/pub/source/v$PG_VERSION/postgresql-$PG_VERSION.tar.bz2" pg.tar.bz2 "$PG_SHA256"
download "https://github.com/pgvector/pgvector/archive/refs/tags/v$PGVECTOR_VERSION.tar.gz" vector.tar.gz "$PGVECTOR_SHA256"
tar -xjf pg.tar.bz2
tar -xzf vector.tar.gz
pg=$work/postgresql-$PG_VERSION
vector=$work/pgvector-$PGVECTOR_VERSION

# A fixed prefix keeps random staging paths out of pg_config and generated headers.
prefix=/opt/pgsql
full=$work/stage$prefix
flags=(--prefix="$prefix" --without-readline --without-icu --with-zlib --disable-rpath)
jobs=${CARGO_BUILD_JOBS:-4}
echo "Building PostgreSQL $PG_VERSION and pgvector $PGVECTOR_VERSION for $target"
cd "$pg"
./configure --quiet "${flags[@]}" CFLAGS=-O2
make -s -j"$jobs"
make -s install DESTDIR="$work/stage"
for module in pg_trgm btree_gin btree_gist amcheck; do
    make -s -j"$jobs" -C "contrib/$module" install DESTDIR="$work/stage"
done
make -s -j"$jobs" -C "$vector" PG_CONFIG="$full/bin/pg_config" OPTFLAGS="" with_llvm=no install
cd "$work"
cat > "$full/manifest.json" <<EOF
{
  "postgres_version": "$PG_VERSION",
  "postgres_sha256": "$PG_SHA256",
  "pgvector_version": "$PGVECTOR_VERSION",
  "pgvector_sha256": "$PGVECTOR_SHA256",
  "package_revision": "$PACKAGE_REVISION",
  "target": "$target",
  "configure_flags": "${flags[*]} CFLAGS=-O2",
  $platform
}
EOF

suffix=$PG_VERSION-$PACKAGE_REVISION-$target
dev=storage-postgres-dev-$suffix
ship=storage-postgres-$suffix
mv "$full" "$dev"
mkdir -p "$ship/bin" "$ship/lib"
for bin in postgres initdb pg_ctl psql pg_dump pg_dumpall pg_restore pg_isready \
           pg_controldata pg_resetwal pg_upgrade pg_checksums vacuumdb createdb; do
    cp "$dev/bin/$bin" "$ship/bin/"
done
cp -R "$dev/share" "$dev/manifest.json" "$ship/"
rm -rf "$ship/share/"{doc,man,locale}
rm "$ship/share/extension/"amcheck*
case $target in
    linux-*) cp -P "$dev/lib/"libpq.so* "$ship/lib/" ;;
    macos-*) cp -P "$dev/lib/"libpq.*dylib "$ship/lib/" ;;
esac
for module in plpgsql dict_snowball vector pg_trgm btree_gin btree_gist; do
    cp "$dev/lib/$module".* "$ship/lib/"
done
cp "$dev/lib/"*_and_* "$dev/lib/"euc2004_sjis2004.* "$ship/lib/"

linux_binary() {
    local file=$1 dep
    if [[ $file == "$ship/"* ]]; then strip --strip-unneeded "$file"; fi
    patchelf --set-rpath "\$ORIGIN/$2" "$file"
    patchelf --print-needed "$file" > needed
    while read -r dep; do
        case "$dep" in
            libc.so.6|libm.so.6|libz.so.1|ld-linux-x86-64.so.2|ld-linux-aarch64.so.1) ;;
            # glibc provided these interfaces in separate files before 2.34.
            libpthread.so.0|libdl.so.2|librt.so.1) ;;
            *) [[ -f ${file%%/*}/lib/$dep ]] || die "$file needs $dep" ;;
        esac
    done < needed
    readelf --version-info "$file" | awk -v file="$file" '
        /Name: GLIBC_/ {
            split($3, v, /[_.]/)
            if (v[2] > 2 || (v[2] == 2 && v[3] > 28)) {
                print file, "requires", $3 > "/dev/stderr"
                exit 1
            }
        }'
}

mac_binary() {
    local file=$1 dep
    if [[ $file == "$ship/"* ]]; then strip -x "$file"; fi
    # Only the versioned libraries have an install name. libpqwalreceiver.dylib is a module.
    if [[ $file == */lib/lib*.[0-9]*.dylib ]]; then
        install_name_tool -id "@loader_path/../lib/${file##*/}" "$file"
    fi
    otool -L "$file" | awk 'NR > 1 {print $1}' > needed
    while read -r dep; do
        if [[ $dep == "$prefix/lib/"* ]]; then
            install_name_tool -change "$dep" "@loader_path/$2/${dep##*/}" "$file"
        fi
    done < needed
    codesign --force --sign - "$file"
    otool -L "$file" | awk 'NR > 1 {print $1}' > needed
    while read -r dep; do
        case "$dep" in
            /usr/lib/libSystem.B.dylib|/usr/lib/libz.1.dylib) ;;
            @loader_path/"$2"/*) [[ -f ${file%%/*}/lib/${dep##*/} ]] || die "$file needs $dep" ;;
            *) die "$file needs $dep" ;;
        esac
    done < needed
}

for package in "$dev" "$ship"; do
    bash "$here/notices.sh" "$pg" "$vector" "$work/$package"
    for file in "$package/bin/"* "$package/lib/"*.so* "$package/lib/"*.dylib \
                "$package/lib/pgxs/src/test/"{isolation,regress}/*; do
        [[ -f $file && ! -L $file ]] || continue
        relative_lib=../lib
        if [[ $file == */pgxs/* ]]; then relative_lib=../../../..; fi
        case $target in
            linux-*) linux_binary "$file" "$relative_lib" ;;
            macos-*) mac_binary "$file" "$relative_lib" ;;
        esac
    done
    # Python gives BSD and GNU hosts the same sorted tar format and metadata.
    python3 - "$package" <<'PY' | gzip -n > "$package.tar.gz"
import os, sys, tarfile

def normalize(entry):
    entry.uid = entry.gid = 0
    entry.uname = entry.gname = ""
    entry.mtime = int(os.environ["SOURCE_DATE_EPOCH"])
    return entry

with tarfile.open(fileobj=sys.stdout.buffer, mode="w|", format=tarfile.GNU_FORMAT) as archive:
    archive.add(sys.argv[1], filter=normalize)
PY
done
"${hash[@]}" "$ship.tar.gz" "$dev.tar.gz" > SHA256SUMS
mv "$ship.tar.gz" "$dev.tar.gz" SHA256SUMS "$out/"
echo "Wrote $out/$ship.tar.gz and $out/$dev.tar.gz"
