#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Build this version and a later one with one more migration, then update
# between them and back on the shipped PostgreSQL, as single programs and as
# whole archives with a product's parts. No earlier release exists.
# Usage: PSYCHE_POSTGRES_PROGRAMS=<unpacked archive> tests/update.sh [--prepare-database-tests]
# Needs Python 3.12 or newer.
set -euo pipefail
: "${PSYCHE_POSTGRES_PROGRAMS:?set it to the unpacked PostgreSQL archive}"
export PSYCHE_POSTGRES_PROGRAMS CARGO_PROFILE_DEV_DEBUG=0
repo=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$repo"
target=${CARGO_TARGET_DIR:-$repo/target}/update
export CARGO_TARGET_DIR=$target/build
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A fixed place lets Cargo reuse the dependencies of the last run.
source=$target/later-source
rm -rf "$source"
mkdir -p "$source"
git ls-files -z --cached --others --exclude-standard |
    while IFS= read -r -d '' file; do [[ ! -e $file ]] || printf '%s\0' "$file"; done |
    tar -c --null -T - | tar -x -C "$source"
python3 -I - "$source" <<'PY'
import re, sys
from pathlib import Path

root = Path(sys.argv[1])

def replace(path, pattern, change):
    text, count = re.subn(pattern, change, (root / path).read_text(), count=1, flags=re.S)
    assert count == 1, f"cannot make a later version, {path} has changed"
    (root / path).write_text(text)

seat = root / "crates/storage/migrations/seat"
number = len(list(seat.glob("*.sql"))) + 1
name = f"{number:03}_later.sql"
# The first change alone would leave a half-migrated store. A seat named
# "blocked" makes the second one fail.
(seat / name).write_text("""
ALTER TABLE psyche_seat.seats ADD COLUMN moved text NOT NULL DEFAULT 'yes';
ALTER TABLE psyche_seat.seats ADD CONSTRAINT movable CHECK (name <> 'blocked');
""")
replace("crates/storage/src/schema.rs", r"const SEAT: \[&str; \d+\] = (.*?)\n\];",
        rf'const SEAT: [&str; {number}] = \1\n    include_str!("../migrations/seat/{name}"),\n];')
# The packages also ask for one another by this exact version.
manifest = root / "Cargo.toml"
text = manifest.read_text()
version = re.search(r'\nversion = "([^"]+)"', text)[1]
manifest.write_text(text.replace(f'"{version}"', '"99.0.0"').replace(f'"={version}"', '"=99.0.0"'))
PY

# Both builds share the compiled dependencies. Only the programs have the same
# place, so the later ones are taken away first.
keep() {
    mkdir -p "$work/$1"
    for program in psyche psyche-worker psyche-terminal; do
        strip -o "$work/$1/$program" "$CARGO_TARGET_DIR/debug/$program"
    done
}
(cd "$source" && cargo build -q -p psys -p psys-tools --bins)
keep later
echo "Later build ready at ${SECONDS}s"
cargo build -q --locked -p psys -p psys-tools --bins
keep earlier
echo "Earlier build ready at ${SECONDS}s"
export PSYCHE_EARLIER="$work/earlier/psyche" PSYCHE_LATER="$work/later/psyche"

# The same two versions as archives of a product that added a part and a
# contract for that version. The later one also brings other database programs.
target_name=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["target"])' \
    "$PSYCHE_POSTGRES_PROGRAMS/manifest.json")
mkdir "$work/notices"
echo "Not generated for this test" > "$work/notices/CRATE-NOTICES.txt"
make_archive() {
    local version=$1 stage="$work/stage-$1"
    mkdir "$stage"
    cp -R "$PSYCHE_POSTGRES_PROGRAMS" "$stage/postgres"
    echo "$version" > "$stage/postgres/share/mark"
    mkdir -p "$stage/parts/shop"
    echo "$version" > "$stage/parts/shop/mark"
    mkdir "$stage/parts/shop/contract"
    printf 'format: unstable-1\nname: Print shop\nmade_for: %s\n' \
        "$("$work/$version/psyche" --version | cut -d ' ' -f 2)" > "$stage/parts/shop/contract/product.yaml"
    base=$(python3 scripts/release/archive.py build --target "$target_name" --programs "$work/$version" \
        --postgres "$stage/postgres" --notices "$work/notices" --out "$stage/base")
    packed=$(python3 scripts/release/archive.py extend "$base" --name print-shop --version "$version" \
        --parts "$stage/parts" --out "$stage/packed")
    tar -xzf "$packed" -C "$stage"
    mv "$stage/$(basename "$packed" .tar.gz)" "$work/$version-archive"
    rm -r "$stage"
    echo "$version archive ready at ${SECONDS}s"
}

# Packing reads only the stripped copies. Wait for both jobs even if one
# fails so cleanup never races a writer.
make_archive earlier &
earlier_pid=$!
make_archive later &
later_pid=$!
result=0
# CI also runs the database unit tests after the rehearsal. Link their
# harness while the archives are still being compressed.
targets=(--bin psyche --test update)
if [[ ${1:-} == --prepare-database-tests ]]; then targets+=(--lib); fi
cargo test -q --locked -p psys "${targets[@]}" --no-run || result=$?
echo "Test build finished at ${SECONDS}s"
wait "$earlier_pid" || result=$?
wait "$later_pid" || result=$?
if ((result)); then exit "$result"; fi
export PSYCHE_EARLIER_ARCHIVE="$work/earlier-archive" PSYCHE_LATER_ARCHIVE="$work/later-archive"

# Nothing here may reach the home of the person who runs it.
export PSYCHE_HOME="$work/home"
# Run the two suites side by side.
cargo test -q --locked -p psys --test update -- --ignored &
suite=$!
cargo test -q --locked -p psys --bin psyche release:: -- --ignored || result=$?
wait "$suite" || result=$?
exit "$result"
