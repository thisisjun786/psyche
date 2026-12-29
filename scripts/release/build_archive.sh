#!/usr/bin/env bash
# Build Psyche for this machine and pack it with a PostgreSQL archive made by
# crates/storage/postgres/server/build.sh.
# Usage: build_archive.sh TARGET POSTGRES.tar.gz OUT
# Needs the pinned Rust toolchain, cargo-about, curl and Python 3.12 or newer.
set -euo pipefail
[[ $# == 3 ]] || { echo "usage: $0 <linux-x86_64|linux-arm64|macos-arm64> <postgres.tar.gz> <out-dir>" >&2; exit 2; }
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
postgres=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
mkdir -p "$3"
out=$(cd "$3" && pwd)
cd "$repo"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/postgres" "$work/programs" "$work/notices"
tar -xzf "$postgres" -C "$work/postgres" --strip-components 1

# ONNX Runtime is linked into psyche from a binary that ort-sys downloads, so
# cargo-about cannot see its licences.
grep -A1 -F 'name = "ort-sys"' Cargo.lock | grep -qxF 'version = "2.0.0-rc.12"' || {
    echo "ort-sys has changed: set the ONNX Runtime release it links and the two checksums below" >&2
    exit 1
}
onnx=$work/notices/onnxruntime
mkdir "$onnx"
for file in LICENSE ThirdPartyNotices.txt; do
    curl -fsSL --retry 3 "https://raw.githubusercontent.com/microsoft/onnxruntime/v1.24.2/$file" -o "$onnx/$file"
done
python3 -I - "$onnx" <<'PY'
import hashlib, sys
from pathlib import Path

for name, expected in {
    "LICENSE": "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
    "ThirdPartyNotices.txt": "0e07b95f3a8d6230037707c5c4a2b554d12c4cb67369669ac255635528ffcee2",
}.items():
    if hashlib.sha256(Path(sys.argv[1], name).read_bytes()).hexdigest() != expected:
        sys.exit(f"SHA256 mismatch for ONNX Runtime's {name}")
PY
cargo about generate --locked --workspace --config scripts/release/about.toml scripts/release/about.hbs \
    --output-file "$work/notices/CRATE-NOTICES.txt" &
about=$!
CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked -p psyche-core -p psyche-tools --bins
wait "$about"
for program in psyche psyche-worker psyche-terminal; do
    cp "${CARGO_TARGET_DIR:-target}/release/$program" "$work/programs/"
done
python3 scripts/release/archive.py build --target "$1" --programs "$work/programs" \
    --postgres "$work/postgres" --notices "$work/notices" --out "$out"
