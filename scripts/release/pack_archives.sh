#!/usr/bin/env bash
# Pack the prepared target directories and publish the batch only after all notices pass.
set -euo pipefail
unset CDPATH GLOBIGNORE
die() { echo "pack_archives: $*" >&2; exit 1; }

[[ $# == 2 && -n $1 && -n $2 ]] || die "usage: pack_archives.sh STAGE OUT"
repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)
[[ -d $1 && ! -L ${1%/} ]] || die "expected a staging directory: $1"
stage=$(cd -P -- "$1" && /bin/pwd -P)
parent=$(cd -P -- "$(dirname -- "$2")" && /bin/pwd -P)
out=$parent/$(basename -- "$2")
[[ $parent/ != "${stage%/}/"* ]] || die "choose an output outside STAGE"
[[ ! -e $out && ! -L $out ]] || die "output already exists: $out"

shopt -s nullglob dotglob
targets=("$stage"/*)
(( ${#targets[@]} )) || die "no targets in $stage"
tmp=$(mktemp -d "$parent/.pack-archives.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
batch=$tmp/${out##*/}
mkdir "$batch"
for target in "${targets[@]}"; do
    name=${target##*/}
    [[ -d $target && ! -L $target ]] || die "expected a target directory: $target"
    [[ $name != @* ]] || die "tar treats $name as an archive input"
    COPYFILE_DISABLE=1 tar -czf "$batch/$name.tar.gz" --no-xattrs --no-acls \
        --exclude='.DS_Store' --exclude='._*' -C "$stage" -- "$name"
done

python3 "$repo/scripts/ci/check_ported_notices.py" --release-dir "$batch"
# Move into the parent so a concurrent OUT cannot become a container for the batch.
mv -n "$batch" "$parent/"
[[ ! -e $batch ]] || die "output already exists: $out"
