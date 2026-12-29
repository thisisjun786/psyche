#!/usr/bin/env python3
"""Reject the name of the original product, LINA, and paths into its files, in every tracked file.

    python3 scripts/ci/check_psyche_alone.py                  # check the working tree
    python3 scripts/ci/check_psyche_alone.py --base HEAD^1    # also: the list gained nothing since that commit
    python3 scripts/ci/check_psyche_alone.py --shrink         # drop crossings the code no longer has
    python3 scripts/ci/check_psyche_alone.py --list           # print every crossing the code has, as lines for the list

The name fails in any spelling (LINA_HOME, lina-server, X-Lina-Token, linaHome), in a file's text and in its path.
EXEMPT lists what must keep it, and why. An entry covers whole files or only the exact words that are fixed there.

Recognise a path by its folder, whether code opens it, a comment names it or a link points to it. .github/psyche-crossings.txt holds the known
crossings, one per line: <file> <path> [<count>]. It is empty, and with --base it cannot grow.

A path that is put together at run time is not seen here. The build or a test then misses the file.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

CROSSINGS = ".github/psyche-crossings.txt"
# Where LINA keeps or kept files. A path in here is LINA's when this repository does not have it, as with core/, which
# was deleted. A first part alone, such as core/ or apps/, is too common in other projects.
PRODUCT_PATHS = (
    "agents/prompts", "behavior-engine/prompts", "crates/behavior/base",
    "apps/client", "apps/dist", "apps/glasses", "apps/native", "apps/scripts", "apps/web", "contracts/openapi",
    "core/benches", "core/build.rs", "core/Cargo.toml", "core/src", "core/tests",
    "deploy/node", "deploy/server", "deploy/slot",
    "docs/releases", "services/browser", "services/helper", "services/node", "services/telegram",
)
PATH = re.compile(r"(?<![\w.-])(?:\.{1,2}/)*((?:" + "|".join(map(re.escape, PRODUCT_PATHS)) + r")(?:/[\w.\[\]-]+)*)(?![\w-])")
# An applied migration never changes, and these licence files and this check name LINA's files on purpose.
UNREAD = (
    "crates/storage/postgres/migrations/", "LICENSES/", "docs/licenses.md",
    CROSSINGS, "scripts/ci/check_psyche_alone.py", "tests/ci/test_check_psyche_alone.py",
)

NAME = re.compile(r"(?<![A-Z])LINA(?![A-Z])|(?<![A-Za-z])lina(?![a-z])|(?<![A-Z])Lina(?![a-z])")
# Roles, settings and functions that the published migrations create. A script or a test that replays them must use these names.
SQL_NAMES = (r"\blina_(?:app|refiner|agent_rows|agent_rls|agent_rls_on_ddl|current_agent|current_person|current_holders|valid_holder|apply_agent_rls|apply_holder_rls)\b"
             r"|\blina\.(?:agent_id|holder_default_owner)\b|\blina_\*")
HOLDER = r"Copyright \(c\) 2026 LINA\b"
ALL = r".+"
# A path, or a folder that ends in "/": the words that may stay, and why.
EXEMPT = {
    "crates/storage/postgres/migrations/": ALL,  # Applied migrations never change.
    "docs/decisions/": ALL,  # Decision records keep why Psyche and its first product are apart.
    ".design-map/": ALL,  # The map and its evidence record the same history.
    "docs/DESIGN-MAP.md": ALL,  # Generated from the map.
    "scripts/ci/check_psyche_alone.py": ALL,  # This check and its tests spell the name they look for.
    "tests/ci/test_check_psyche_alone.py": ALL,
    "scripts/ci/test_public_names.py": ALL,
    "docs/development/ci.md": r"the name LINA in any spelling",  # Documents this check.
    # The holder of the original copyright. The notice must stay with the code (docs/licenses.md).
    "README.md": HOLDER,
    "CLA.md": ALL,  # Names the party that receives the contributor's grant.
    "crates/runtime/examples/one_turn.rs": HOLDER,
    "crates/tools/src/confine.rs": HOLDER,
    "docs/licenses.md": HOLDER,
    # Recognises that holder's own notices and rejects its retired licence.
    "scripts/ci/check_ported_notices.py": r"LicenseRef-LINA-Module-1\.1|\(\?:the \)\?LINA\\b|\)\*LINA\\b",
    "tests/ci/test_release_notices.py": ALL,
    "crates/behavior/tests/definitions.rs": r'!text\.contains\("LINA"\)',  # Asserts that the shared rules lack the name.
    "crates/storage/AGENTS.md": SQL_NAMES,
    "crates/storage/postgres/initdb/10-original-store.sh": SQL_NAMES,
    "crates/storage/tests/recovery/dependencies.rs": SQL_NAMES,
    "crates/storage/tests/upgrade.sh": SQL_NAMES,
    "docs/store.md": SQL_NAMES,
}
# Any guide may link to the decision that sets the boundary.
BOUNDARY_ADR = "0006-lina-is-built-on-psyche.md"

Key = tuple[str, str]


def git(root: Path, *args: str) -> str:
    return subprocess.run(["git", *args], cwd=root, capture_output=True, check=True).stdout.decode("utf-8", "surrogateescape")


def scan(root: Path) -> dict[Key, list[int]]:
    """The lines of every crossing. A link counts as line 1."""
    where: dict[Key, list[int]] = {}
    tracked = list(filter(None, git(root, "ls-files", "-z").split("\0")))
    here = {*tracked, *(str(folder) for file in tracked for folder in Path(file).parents)}
    for file in tracked:
        full = root / file
        if file.startswith(UNREAD) or not (full.is_symlink() or full.is_file()):
            continue
        data = str(full.readlink()).encode() if full.is_symlink() else full.read_bytes()
        if b"\0" in data[:8000]:
            continue
        for number, line in enumerate(data.decode("utf-8", "replace").split("\n"), 1):
            for match in PATH.finditer(line):
                key = (file, match[1].rstrip("."))
                if key[1] not in here:
                    where.setdefault(key, []).append(number)
    return where


def read(text: str) -> Counter[Key]:
    listed: Counter[Key] = Counter()
    for number, line in enumerate(text.splitlines(), 1):
        if not (fields := line.split()) or line.startswith("#"):
            continue
        if len(fields) not in (2, 3) or (len(fields) == 3 and not fields[2].isdigit()) or (fields[0], fields[1]) in listed:
            raise SystemExit(f"{CROSSINGS}:{number}: expected '<file> <path> [<count>]', each only once")
        listed[fields[0], fields[1]] = int(fields[2]) if len(fields) == 3 else 1
    return listed


def entry(key: Key, count: int) -> str:
    return " ".join(key) + (f" {count}" if count > 1 else "")


def shrunk(text: str, found: Counter[Key]) -> str:
    """The list with its entries lowered or dropped to what the code has. It never gains one."""
    kept = []
    for line in text.splitlines():
        if line.strip() and not line.startswith("#"):
            [(key, count)] = read(line).items()
            if not (count := min(count, found[key])):
                continue
            line = entry(key, count)
        kept.append(line)
    return "\n".join(kept) + "\n"


def grown(before: Counter[Key], now: Counter[Key], root: Path) -> Counter[Key]:
    """What the list gained, apart from the entries of files that moved."""
    moved: Counter[str] = Counter()
    for (file, path), count in before.items():
        if not (root / file).exists():
            moved[path] += count
    more: Counter[Key] = Counter()
    for key, count in (now - before).items():
        taken = min(count, moved[key[1]])
        moved[key[1]] -= taken
        more[key] = count - taken
    return +more


def exemption(path: str) -> str | None:
    folders = [f"{folder}/" for folder in Path(path).parents]
    return next((EXEMPT[key] for key in (path, *folders) if key in EXEMPT), None)


def product_names(root: Path) -> list[str]:
    """Every use of the name that EXEMPT does not cover."""
    errors = []
    for path in filter(None, git(root, "ls-files", "-z").split("\0")):
        file = root / path
        allowed = exemption(path)
        if allowed == ALL or not (file.is_symlink() or file.is_file()):
            continue
        if NAME.search(path):
            errors.append(f"{path}: rename the file, its path holds the name of the original product")
        data = str(file.readlink()).encode() if file.is_symlink() else file.read_bytes()
        if b"\0" in data[:8000]:
            continue
        for number, line in enumerate(data.decode("utf-8", "replace").split("\n"), 1):
            line = line.replace(BOUNDARY_ADR, "")
            if NAME.search(re.sub(allowed, "", line) if allowed else line):
                errors.append(f"{path}:{number}: use Psyche or the name supplied by the product")
    return errors


def check(root: Path, base: str | None, shrink: bool) -> int:
    names = product_names(root)
    for error in names:
        print(error)
    listing = root / CROSSINGS
    where = scan(root)
    found = Counter({key: len(lines) for key, lines in where.items()})
    if shrink:
        listing.write_text(shrunk(listing.read_text(encoding="utf-8"), found), encoding="utf-8")
    listed = read(listing.read_text(encoding="utf-8"))
    more: Counter[Key] = Counter()
    if base and git(root, "ls-tree", base, "--", CROSSINGS):
        before: Counter[Key] = Counter()
        # Compare the same files and prompt targets across the engine directory moves.
        moves = {
            "agents/": "behavior-engine/",
            "storage/": "crates/storage/",
            "toolbox/": "crates/method/",
            "cognition-engine/": "crates/cognition/",
            "storage-engine/": "crates/storage/",
            "world-engine/": "crates/world/",
            "method-engine/": "crates/method/",
            "contracts/masking/": "crates/masking/",
            "tests/mock-gateway/": "crates/mock-gateway/",
        }
        for (file, path), count in read(git(root, "show", f"{base}:{CROSSINGS}")).items():
            if not (root / file).exists():
                for old, new in moves.items():
                    if file.startswith(old):
                        file = new + file.removeprefix(old)
                        break
            if path.startswith("agents/prompts/"):
                path = "behavior-engine/" + path.removeprefix("agents/")
            before[file, path] += count
        more = grown(before, listed, root)
    new, gone = found - listed, listed - found
    for key in sorted(new):
        known = f" ({listed[key]} known, {found[key]} found)" if listed[key] else ""
        print(f"{key[0]}:{where[key][-1]}: a path into LINA's files: {key[1]}{known}")
    for key, count in sorted(gone.items()):
        print(f"{CROSSINGS}: gone from the code, remove it with --shrink: {entry(key, count)}")
    for key, count in sorted(more.items()):
        print(f"{CROSSINGS}: the list only shrinks, and this is not in it at {base}: {entry(key, count)}")
    if new or more:
        print("\nKeep shared files in Psyche or have the product supply its own files.")
    print(f"check_psyche_alone: {found.total()} known crossing(s) in {len(found)} entries, {new.total()} new, {gone.total()} gone")
    return 1 if names or new or gone or more else 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    ap.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    ap.add_argument("--base", help="a commit whose list this one may not exceed")
    ap.add_argument("--shrink", action="store_true", help="drop crossings the code no longer has")
    ap.add_argument("--list", action="store_true", help="print every crossing the code has and check nothing")
    args = ap.parse_args()
    if args.list:
        print("\n".join(entry(key, len(lines)) for key, lines in sorted(scan(args.root).items())))
        return 0
    return check(args.root, args.base, args.shrink)


if __name__ == "__main__":
    sys.exit(main())
