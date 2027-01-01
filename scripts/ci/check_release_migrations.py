#!/usr/bin/env python3
"""Check migration immutability, numbering and data retention against a release or a PR base.

Release candidates on main compare with the previous release tag. CI checks the merge
commit against its first parent so migrations merged since the last release are protected too.

    python3 scripts/ci/check_release_migrations.py --base HEAD^1
    python3 scripts/ci/check_release_migrations.py
    python3 scripts/ci/check_release_migrations.py --tag v0.0.1-alpha.1.1 --head HEAD
"""

from __future__ import annotations

import argparse
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

import check_migration_data
import check_migration_numbers
from check_migration_numbers import GitError, Migration, _commit, _git, migrations_at


@dataclass(frozen=True)
class Violation:
    kind: Literal["modified", "deleted"]
    path: str
    baseline: str


def latest_release_tag(repo: Path, head_commit: str) -> str | None:
    out = _git(repo, "-c", "versionsort.suffix=-", "tag", "--list", "v*", "--sort=-v:refname")
    for raw in out.splitlines():
        tag = raw.strip()
        if not tag:
            continue
        tag_commit = _git(repo, "rev-parse", "--verify", "--quiet", f"{tag}^{{commit}}", check=False).strip()
        if not tag_commit or tag_commit == head_commit:
            continue
        return tag
    return None


def judge(baseline: str, released: tuple[Migration, ...], current: tuple[Migration, ...]) -> tuple[Violation, ...]:
    current_by_name = {blob.key: blob for blob in current}
    violations: list[Violation] = []
    for blob in sorted(released, key=lambda item: item.path):
        match = current_by_name.get(blob.key)
        if match is None:
            violations.append(Violation("deleted", blob.path, baseline))
        elif match.oid != blob.oid:
            violations.append(Violation("modified", match.path, baseline))
    return tuple(violations)


def render(violation: Violation) -> str:
    action = "was deleted or renamed" if violation.kind == "deleted" else "was modified"
    return (
        f"::error file={violation.path}::{violation.path} was present in {violation.baseline} "
        f"and {action}; applied migrations are immutable (add a new migration instead)"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--base", dest="baseline", help="base commit for a pull request")
    source.add_argument("--tag", dest="baseline", help="release tag to compare against (default: latest v* tag before --head)")
    parser.add_argument("--head", default="HEAD", help="head commit (default: HEAD)")
    parser.add_argument("--repo", type=Path, default=Path.cwd())
    parser.add_argument(
        "--allow-missing-tag",
        action="store_true",
        help="exit 0 instead of 2 when no prior v* release tag exists",
    )
    args = parser.parse_args(argv)
    repo = args.repo.resolve()
    try:
        head_commit = _commit(repo, args.head)
        baseline = args.baseline if args.baseline is not None else latest_release_tag(repo, head_commit)
        if baseline is None:
            if args.allow_missing_tag:
                print("check_release_migrations: no prior v* release tag found; skipped (--allow-missing-tag)")
                return 0
            print(
                "check_release_migrations: no prior v* release tag found (pass --tag <tag> or --allow-missing-tag)",
                file=sys.stderr,
            )
            return 2
        released = migrations_at(repo, baseline)
        current = migrations_at(repo, head_commit, allow_legacy=False)
    except GitError as exc:
        print(f"check_release_migrations: {exc}", file=sys.stderr)
        return 2
    rc = 0
    if violations := judge(baseline, released, current):
        print("\n".join(render(item) for item in violations))
        print(
            f"check_release_migrations: {len(violations)} applied migration(s) changed since {baseline}",
            file=sys.stderr,
        )
        rc = 1
    else:
        added = len(current) - len(released)
        print(f"check_release_migrations: all {len(released)} migration(s) from {baseline} are unchanged ({added} added)")
    numbers = check_migration_numbers.check(released, current)
    try:
        data = check_migration_data.check(repo, released, current)
    except GitError as exc:
        print(f"check_release_migrations: {exc}", file=sys.stderr)
        return 2
    return max(rc, numbers, data)


if __name__ == "__main__":
    sys.exit(main())
