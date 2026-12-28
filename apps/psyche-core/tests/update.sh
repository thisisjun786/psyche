#!/usr/bin/env bash
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
# Build this version and a later one with one more migration, then update
# between them and back on the shipped PostgreSQL. No earlier release exists.
# Usage: PSYCHE_POSTGRES_PROGRAMS=<unpacked archive> tests/update.sh
set -euo pipefail
: "${PSYCHE_POSTGRES_PROGRAMS:?set it to the unpacked PostgreSQL archive}"
export PSYCHE_POSTGRES_PROGRAMS CARGO_PROFILE_DEV_DEBUG=0
repo=$(cd "$(dirname "$0")/../../.." && pwd)
cd "$repo"
target=${CARGO_TARGET_DIR:-$repo/target}/update
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# A fixed place lets Cargo reuse the dependencies of the last run.
source=$target/later-source
rm -rf "$source"
mkdir -p "$source" "$work/programs"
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

seat = root / "crates/seat-pg/migrations"
number = len(list(seat.glob("*.sql"))) + 1
name = f"{number:03}_later.sql"
# The first change alone would leave a half-migrated store. A seat named
# "blocked" makes the second one fail.
(seat / name).write_text("""
ALTER TABLE psyche_seat.seats ADD COLUMN moved text NOT NULL DEFAULT 'yes';
ALTER TABLE psyche_seat.seats ADD CONSTRAINT movable CHECK (name <> 'blocked');
""")
replace("crates/seat-pg/src/lib.rs", r"(const MIGRATIONS: .*?)\n\];",
        rf'\1\n    include_str!("../migrations/{name}"),\n];')
replace("crates/storage/src/recovery/postgres.rs", r"const SUPPORTED: \[i32; \d+\] = \[.*?\];",
        f"const SUPPORTED: [i32; {number}] = {list(range(1, number + 1))};")
replace("Cargo.toml", r'\nversion = "[^"]+"', '\nversion = "99.0.0"')
PY

# The two builds share nothing, so they can run side by side.
(cd "$source" && CARGO_TARGET_DIR="$target/later" cargo build -q -p psyche-core --bin psyche) &
later=$!
CARGO_TARGET_DIR="$target/earlier" cargo test -q --locked -p psyche-core --bin psyche --test update --no-run
CARGO_TARGET_DIR="$target/earlier" cargo build -q --locked -p psyche-core --bin psyche
wait "$later"
for version in earlier later; do
    strip -o "$work/programs/$version" "$target/$version/debug/psyche"
done
export PSYCHE_EARLIER="$work/programs/earlier" PSYCHE_LATER="$work/programs/later"
export CARGO_TARGET_DIR="$target/earlier"
# Build first, then run the two suites side by side.
cargo test -q --locked -p psyche-core --test update -- --ignored &
suite=$!
result=0
cargo test -q --locked -p psyche-core --bin psyche release:: -- --ignored || result=$?
wait "$suite" || result=$?
exit "$result"
