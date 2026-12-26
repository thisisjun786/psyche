#!/usr/bin/env bash
# Run on the source trees whose SHA-256 sums the build has checked.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
if [[ $# != 3 ]]; then
    echo "usage: $0 PG_SOURCE VECTOR_SOURCE PACKAGE_DIR" >&2
    echo "       $0 --update-licences PG_SOURCE VECTOR_SOURCE" >&2
    exit 2
fi

if [[ $1 == --update-licences ]]; then
    python3 - "$here/licenses" "$2/COPYRIGHT" "$3/LICENSE" <<'PY'
import re
import subprocess
import sys
from pathlib import Path

directory, pg, vector = map(Path, sys.argv[1:])
pairs = [(directory / "PostgreSQL.txt", pg), (directory / "pgvector.txt", vector)]
year = re.compile(rb"^(Portions Copyright \(c\) )\d{4}(-\d{4})?(?=, )", re.M)
review = False
for target, source in pairs:
    old, new = target.read_bytes(), source.read_bytes()
    if old == new:
        continue
    result = subprocess.run(["diff", "-u", str(target), str(source)])
    if result.returncode != 1:
        sys.exit("Could not compare {} and {}".format(target, source))
    review |= year.sub(rb"\1", old) != year.sub(rb"\1", new)
    target.write_bytes(new)
if review:
    print("Licence text changed beyond copyright years. Review the diff.", file=sys.stderr)
    sys.exit(3)
PY
    exit 0
fi

check_licence() {
    if ! cmp -s "$1" "$here/licenses/$2"; then
        echo "$1 does not match $here/licenses/$2. Run $0 --update-licences PG_SOURCE VECTOR_SOURCE and review the diff." >&2
        exit 1
    fi
}
check_licence "$1/COPYRIGHT" PostgreSQL.txt
check_licence "$2/LICENSE" pgvector.txt

mkdir -p "$3/licenses/LICENSES"
cp "$here/../../../../LICENSE" "$3/licenses/"
cp "$here/licenses/"{PostgreSQL,pgvector,Snowball-BSD-3-Clause}.txt "$3/licenses/LICENSES/"

python3 - "$1" "$3/licenses/PostgreSQL-parts.txt" <<'PY'
import re
import sys
from pathlib import Path

pg, output = map(Path, sys.argv[1:])
version = re.search(r"^AC_INIT\(\[PostgreSQL\], \[(\d+)\.", (pg / "configure.ac").read_text(), re.M)
if not version or version[1] != "18":
    sys.exit("Review the notice list for this PostgreSQL major version")

bsd = ("Redistributions in binary form", "SUCH DAMAGE.")
isc = ("permission notice appear in all copies", "PERFORMANCE OF THIS SOFTWARE.")
mit = ("Permission is hereby granted", "OTHER DEALINGS IN THE SOFTWARE.")
notices = {
    "backend/regex/COPYRIGHT": ("Henry Spencer", "included verbatim", "rest of PostgreSQL."),
    "backend/regex/regc_locale.c": ("1998 by Scriptics", "included verbatim", "terms specified in this license."),
    "backend/optimizer/geqo/geqo_copy.c": ("Darrell L. Whitley", "free distribution", "included in any copy."),
    "backend/lib/hyperloglog.c": mit,
    "include/common/hashfn_unstable.h": mit,
    "backend/utils/mb/wstrcmp.c": bsd,
    "backend/utils/mb/wstrncmp.c": bsd,
    "include/lib/sort_template.h": bsd,
    "timezone/strftime.c": bsd,
    "common/md5.c": bsd,
    "common/sha1.c": bsd,
    "common/sha2.c": bsd,
    "backend/utils/adt/inet_cidr_ntop.c": isc,
    "backend/utils/adt/inet_net_pton.c": isc,
    "port/inet_net_ntop.c": isc,
    "port/bsearch_arg.c": bsd,
    "port/pgmkdirp.c": bsd,
    "port/snprintf.c": bsd,
    "port/strlcat.c": isc,
    "port/strlcpy.c": isc,
    "port/timingsafe_bcmp.c": isc,
    "port/inet_aton.c": bsd,
    "port/mkdtemp.c": bsd,
    "port/getopt.c": bsd,
    "port/getopt_long.c": bsd,
    "port/strsep.c": bsd,
}

parts = []
for name, markers in notices.items():
    path = pg / "src" / name
    if not path.is_file():
        sys.exit("Missing PostgreSQL notice source: {}".format(path))
    text = path.read_text(encoding="utf-8")
    if name.endswith("/COPYRIGHT"):
        blocks = [text]
    elif name.endswith("/geqo_copy.c"):
        # Whitley's notice has a separate C comment on each line.
        blocks = re.findall(r"(?:^/\*[^\n]*\*/\n)+", text, re.M)
    else:
        blocks = re.findall(r"/\*.*?\*/", text, re.S)
    matches = []
    for block in blocks:
        plain = " ".join(block.replace("*", " ").split())
        if "Copyright" in plain and all(marker in plain for marker in markers):
            matches.append(block)
    if len(matches) != (2 if name == "port/mkdtemp.c" else 1):
        sys.exit("Missing or incomplete PostgreSQL notice in {}".format(path))
    parts.append("=== src/{} ===\n".format(name) + "\n".join(dict.fromkeys(matches)))

output.write_text("\n\n".join(parts) + "\n", encoding="utf-8")
PY
