#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Block feature pull requests from committing generated docs/DESIGN-MAP.md.

    python3 scripts/ci/check_design_map_doc.py --base HEAD^1 --head HEAD

Only the summary publisher workflow (.github/workflows/sync-design-map-doc.yml) on branch
``automation/design-map-summary`` updates ``docs/DESIGN-MAP.md``. Feature branches edit
``.design-map/`` and leave ``docs/DESIGN-MAP.md`` untouched so concurrent PRs do not conflict.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from pathlib import Path

DESIGN_MAP_DOC = "docs/DESIGN-MAP.md"
ALLOWED_BRANCH = "automation/design-map-summary"


def changed_design_map_doc(repo: Path, base: str, head: str) -> bool:
    completed = subprocess.run(
        ["git", "diff", "--name-only", "--no-renames", "-z", base, head, "--", DESIGN_MAP_DOC],
        cwd=repo,
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
    )
    if completed.returncode != 0:
        raise RuntimeError(completed.stderr.strip() or f"git diff {base} {head} failed")
    return DESIGN_MAP_DOC in [entry for entry in completed.stdout.split("\0") if entry]


def check_repo(repo: Path, *, base: str, head: str, event: str, head_ref: str) -> list[str]:
    if event != "pull_request":
        return []
    if head_ref == ALLOWED_BRANCH:
        return []
    if changed_design_map_doc(repo, base, head):
        return [
            f"{DESIGN_MAP_DOC}: generated on main by .github/workflows/sync-design-map-doc.yml "
            f"(branch '{ALLOWED_BRANCH}'). Leave {DESIGN_MAP_DOC} out of feature pull requests "
            f"and edit .design-map/ instead."
        ]
    return []


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--base", default="HEAD^1", help="Base git revision (default: HEAD^1)")
    parser.add_argument("--head", default="HEAD", help="Head git revision (default: HEAD)")
    parser.add_argument(
        "--event",
        default=os.environ.get("GITHUB_EVENT_NAME", "pull_request"),
        help="GitHub Actions event name (default: GITHUB_EVENT_NAME or pull_request)",
    )
    parser.add_argument(
        "--head-ref",
        default=os.environ.get("GITHUB_HEAD_REF", ""),
        help="Pull request head branch name (default: GITHUB_HEAD_REF)",
    )
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    args = parser.parse_args(argv)
    try:
        errors = check_repo(
            args.repo.resolve(),
            base=args.base,
            head=args.head,
            event=args.event,
            head_ref=args.head_ref,
        )
    except RuntimeError as exc:
        print(f"check_design_map_doc: {exc}", file=sys.stderr)
        return 2
    for error in errors:
        print(f"::error file={DESIGN_MAP_DOC}::{error}", file=sys.stderr)
    if errors:
        return 1
    print(f"check_design_map_doc: {DESIGN_MAP_DOC} policy satisfied")
    return 0


if __name__ == "__main__":
    sys.exit(main())
