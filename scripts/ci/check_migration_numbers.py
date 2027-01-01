#!/usr/bin/env python3
"""Fail when a change adds a store migration numbered too low, or two files share a number.

    python scripts/ci/check_migration_numbers.py --base HEAD^1
    python scripts/ci/check_migration_numbers.py --base A --head B
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from collections import defaultdict, namedtuple
from dataclasses import dataclass
from pathlib import Path

DIR = "crates/storage/postgres/migrations"
PRODUCT = "crates/storage/migrations"
LEGACY_DIRS = ("storage-engine/postgres/migrations", "storage/postgres/migrations", "services/store/migrations")
_NAME = re.compile(r"^(\d{4})_[a-z0-9_]+\.sql$")
_PRODUCT_NAME = re.compile(r"^(\d{3})(?:_.+)?\.sql$")


@dataclass(frozen=True)
class Migration:
    number: str
    path: str
    oid: str
    series: str

    @property
    def key(self) -> tuple[str, str]:
        return self.series, self.path.rsplit("/", 1)[-1]


class GitError(RuntimeError):
    pass

Below = namedtuple("Below", "path number highest")
Shared = namedtuple("Shared", "number paths")

def _git(repo: Path, *args: str, check: bool = True) -> str:
    proc = subprocess.run(
        ["git", *args], cwd=repo, capture_output=True, text=True,
        encoding="utf-8", errors="surrogateescape", stdin=subprocess.DEVNULL, timeout=60, check=False,
    )
    if check and proc.returncode != 0:
        raise GitError(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc.stdout

def _commit(repo: Path, rev: str) -> str:
    got = _git(repo, "rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}", check=False).strip()
    if not got:
        raise GitError(f"not a commit: {rev}")
    return got

def migrations_at(repo: Path, rev: str, *, allow_legacy: bool = True) -> tuple[Migration, ...]:
    """One series per product schema, plus the original store under its current or former root."""
    commit = _commit(repo, rev)
    roots = (DIR, *LEGACY_DIRS) if allow_legacy else (DIR,)
    out = _git(repo, "ls-tree", "-r", "-z", commit, "--", PRODUCT, *roots)
    product: list[Migration] = []
    stores: dict[str, list[Migration]] = defaultdict(list)
    for entry in out.rstrip("\0").split("\0"):
        if not entry:
            continue
        meta, path = entry.split("\t", 1)
        _, kind, oid = meta.split()
        if kind != "blob":
            continue
        folder, _, name = path.rpartition("/")
        if folder.startswith(PRODUCT + "/"):
            if match := _PRODUCT_NAME.fullmatch(name):
                product.append(Migration(match[1], path, oid, folder))
        elif match := _NAME.fullmatch(name):
            for root in roots:
                if path.startswith(root + "/"):
                    stores[root].append(Migration(match[1], path, oid, DIR))
                    break
    original = next((stores[root] for root in roots if root in stores), [])
    return tuple(original + product)


def ceilings(base: tuple[Migration, ...]) -> dict[str, str]:
    highest: dict[str, str] = {}
    for item in base:
        highest[item.series] = max(highest.get(item.series, ""), item.number)
    return highest


def judge(base: tuple[Migration, ...], head: tuple[Migration, ...]) -> tuple[Below | Shared, ...]:
    base_names = {item.key for item in base}
    highest = ceilings(base)
    below = []
    by_number: dict[tuple[str, str], list[str]] = defaultdict(list)
    for item in head:
        ceiling = highest.get(item.series)
        if item.key not in base_names and ceiling is not None and item.number <= ceiling:
            below.append(Below(item.path, item.number, ceiling))
        by_number[item.series, item.number].append(item.path)
    shared = [Shared(num, tuple(sorted(paths))) for (_, num), paths in sorted(by_number.items()) if len(paths) > 1]
    return tuple(below + shared)


def render(finding: Below | Shared) -> str:
    if isinstance(finding, Below):
        return f"::error file={finding.path}::{finding.path} is numbered {finding.number}, at or below {finding.highest}; number it above {finding.highest}"
    return f"::error::{' and '.join(finding.paths)} share the number {finding.number}"

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", default="HEAD^1", help="base commit (default: HEAD^1)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base, head = migrations_at(repo, args.base), migrations_at(repo, args.head)
    except GitError as exc:
        print(f"check_migration_numbers: {exc}", file=sys.stderr)
        return 2
    return check(base, head)


def check(base: tuple[Migration, ...], head: tuple[Migration, ...]) -> int:
    if findings := judge(base, head):
        print("\n".join(render(item) for item in findings))
        return 1
    for series, highest in ceilings(base).items():
        print(f"check_migration_numbers: {series} additions are above {highest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
