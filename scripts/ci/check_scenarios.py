#!/usr/bin/env python3
"""Fail when a change breaks the identity of an official scenario (crates/method/SCENARIOS.md).

    python3 scripts/ci/check_scenarios.py [--base HEAD^1] [--head HEAD]

The catalogs of all packs in crates/packs count as one. Compared with the base commit, a removed ID must be in retired.txt, a retired ID stays there and names no
definition again, and a changed definition has a higher version. A file the build would leave out, such as a
definition named .yml, is refused. What one tree alone can show, such as an unknown kit or a file not
named by its ID, is refused by crates/method/tests/shipped.rs.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path

from check_migration_numbers import GitError, _commit, _git

PACKS = "crates/packs"
# Where the one catalog stood before each pack had its own.
LEGACY = ("crates/method/scenarios", "method-engine/scenarios", "toolbox/scenarios")
_VERSION = re.compile(r"^version: *([0-9]+) *$", re.MULTILINE)


@dataclass(frozen=True)
class Catalog:
    """All packs together: each definition by ID, its path, the retired IDs, and the paths that break the rules."""

    definitions: dict[str, str]
    paths: dict[str, str]
    retired: frozenset[str]
    others: frozenset[str]
    twice: frozenset[str]


def _entries(repo: Path, commit: str, folder: str) -> list[tuple[str, str]]:
    tree = _git(repo, "ls-tree", "-z", commit, "--", f"{folder}/")
    return [tuple(entry.split("\t", 1)) for entry in tree.split("\0") if entry]


def catalog_at(repo: Path, rev: str, *, allow_legacy: bool = False) -> Catalog:
    commit = _commit(repo, rev)
    entries = [found for _, pack in _entries(repo, commit, PACKS) for found in _entries(repo, commit, f"{pack}/scenarios")]
    for folder in LEGACY if allow_legacy else ():
        entries = entries or _entries(repo, commit, folder)
    definitions: dict[str, str] = {}
    paths: dict[str, str] = {}
    retired: set[str] = set()
    others: set[str] = set()
    twice: set[str] = set()
    for about, path in entries:
        name = path.rsplit("/", 1)[-1]
        # A folder or a link holds something else here than what the build reads.
        if not about.startswith("100"):
            others.add(path)
        elif Path(name).suffix == ".yaml":
            key = name.removesuffix(".yaml")
            if key in paths:
                twice.add(path)
                continue
            paths[key] = path
            definitions[key] = _git(repo, "show", f"{commit}:{path}")
        elif name == "retired.txt":
            lines = (line.strip() for line in _git(repo, "show", f"{commit}:{path}").splitlines())
            retired.update(line for line in lines if line and not line.startswith("#"))
        elif name != "README.md":
            others.add(path)
    return Catalog(definitions, paths, frozenset(retired), frozenset(others), frozenset(twice))


def _version(text: str) -> int | None:
    found = _VERSION.search(text)
    return int(found.group(1)) if found else None


def judge(base: Catalog, head: Catalog) -> list[str]:
    findings = [
        f"{head.paths[name]} has no line `version: <number>`"
        for name, text in sorted(head.definitions.items())
        if _version(text) is None
    ]
    for path in sorted(head.twice):
        findings.append(f"{path} uses the ID of a scenario in another pack: give it a new one")
    for path in sorted(head.others):
        findings.append(f"{path} is not shipped: a definition is a plain file named <id>.yaml")
    for name in sorted(base.definitions.keys() - head.definitions.keys() - head.retired):
        findings.append(f"{name} was removed: add it to scenarios/retired.txt of its pack")
    for name in sorted(base.retired - head.retired):
        findings.append(f"{name} was retired and stays in scenarios/retired.txt of its pack")
    for name in sorted((base.retired | head.retired) & head.definitions.keys()):
        findings.append(f"{head.paths[name]} uses a retired ID: give the scenario a new one")
    for name in sorted(base.definitions.keys() & head.definitions.keys()):
        before, after = base.definitions[name], head.definitions[name]
        old, new = _version(before), _version(after)
        if before != after and old is not None and new is not None and new <= old:
            findings.append(f"{head.paths[name]} changed: raise its version above {old}")
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", default="HEAD^1", help="base commit (default: HEAD^1)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        base, head = catalog_at(repo, args.base, allow_legacy=True), catalog_at(repo, args.head)
    except GitError as exc:
        print(f"check_scenarios: {exc}", file=sys.stderr)
        return 2
    if findings := judge(base, head):
        print("\n".join(f"::error::{finding}" for finding in findings))
        return 1
    print(f"check_scenarios: {len(head.definitions)} definition(s), {len(head.retired)} retired")
    return 0


if __name__ == "__main__":
    sys.exit(main())
