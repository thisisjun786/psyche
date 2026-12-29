#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
set -euo pipefail
[[ $# == 2 ]] || { echo "usage: check-h.sh DATA NEW_OUTPUT" >&2; exit 64; }
kit=$(cd "$(dirname "$0")" && pwd)
data=$(cd "$1" && pwd)
mkdir "$2"
out=$(cd "$2" && pwd)
python3 "$kit/verify.py" "$data" "$out" prepare
export CHECK_H=1 PREPARE_READS=1 REDRAW=1
unset KIT_BINARY
for seat in file postgres; do
    bash "$kit/run.sh" "$data" "$out/$seat" "$seat" | tee "$out/$seat.log"
done
python3 "$kit/verify.py" "$data" "$out" verify | tee "$out/summary.txt"
