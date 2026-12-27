#!/usr/bin/env python3
"""Classify changed files into Psyche CI lanes and flag irreversible paths.

    python3 scripts/ci/psyche_lanes.py --event pull_request --base HEAD^1 --head HEAD

On `push` and `workflow_dispatch`, every execution lane (`rust`, `postgres`, `toolbox`)
evaluates to `true`. On `pull_request`, paths are classified against the domain table
below, failing open to all `true` when the diff is empty or unavailable.
"""

from __future__ import annotations

import argparse
import os
import subprocess
import sys
from collections.abc import Sequence
from dataclasses import dataclass

PLAIN_DOC_SUFFIXES: tuple[str, ...] = (".md",)
PLAIN_DOC_DIRS: tuple[str, ...] = ("docs/", ".design-map/", ".agents/")
PLAIN_DOC_FILENAMES: frozenset[str] = frozenset({"AGENTS.md"})

WIDE_PATHS: tuple[str, ...] = (
    ".github/workflows/ci.yml",
    "scripts/ci/psyche_lanes.py",
)

RUST_EXCLUDED_PREFIXES: tuple[str, ...] = (
    ".design-map/",
    "tests/ci/",
    "scripts/ci/",
)
RUST_EXCLUDED_FILES: frozenset[str] = frozenset({
    ".github/psyche-crossings.txt",
})

TOOLBOX_PREFIXES: tuple[str, ...] = (
    "crates/method/",
    *WIDE_PATHS,
)

# Transitive workspace closure of psyche-seat-pg, psyche-recall-pg, psyche-core,
# and tests/seat-kit, plus crates/storage/ migrations.
POSTGRES_PREFIXES: tuple[str, ...] = (
    "crates/behavior/",
    "crates/children/",
    "crates/cognition/",
    "crates/compact/",
    "crates/core/",
    "crates/loop/",
    "crates/masking/",
    "crates/model/",
    "crates/outlets/",
    "crates/permission/",
    "crates/recall-pg/",
    "crates/record/",
    "crates/runtime/",
    "crates/seat-pg/",
    "crates/storage/",
    "crates/tools/",
    "crates/types/",
    "crates/world/",
    "tests/seat-kit/",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    *WIDE_PATHS,
)

IRREVERSIBLE_PREFIXES: tuple[str, ...] = (
    "crates/storage/postgres/migrations/",
    "contracts/",
    "crates/contract/",
    "crates/permission/",
    "crates/outlets/",
    "docs/decisions/",
)

_MAX_SUMMARY_PATHS = 20


@dataclass(frozen=True)
class LaneDecision:
    rust: bool
    postgres: bool
    toolbox: bool
    irreversible_paths: tuple[str, ...]
    reason: str

    @property
    def irreversible(self) -> bool:
        return bool(self.irreversible_paths)

    def outputs(self) -> dict[str, str]:
        return {
            "rust": str(self.rust).lower(),
            "postgres": str(self.postgres).lower(),
            "toolbox": str(self.toolbox).lower(),
            "irreversible": str(self.irreversible).lower(),
        }


def _normalize(path: str) -> str:
    cleaned = path.strip()
    while cleaned.startswith("./"):
        cleaned = cleaned[2:]
    return cleaned


def is_plain_doc(path: str) -> bool:
    """Return True for Markdown documentation that does not affect code builds or tests."""
    p = _normalize(path)
    if not p:
        return False
    basename = p.rsplit("/", 1)[-1]
    if basename in PLAIN_DOC_FILENAMES:
        return True
    if not p.endswith(PLAIN_DOC_SUFFIXES):
        return False
    return "/" not in p or p.startswith(PLAIN_DOC_DIRS)


def _matches_prefix(path: str, prefixes: tuple[str, ...]) -> bool:
    return any(
        path.startswith(prefix) if prefix.endswith("/") else path == prefix
        for prefix in prefixes
    )


def _needs_rust(path: str) -> bool:
    if _matches_prefix(path, WIDE_PATHS):
        return True
    if is_plain_doc(path):
        return False
    if path in RUST_EXCLUDED_FILES:
        return False
    if _matches_prefix(path, RUST_EXCLUDED_PREFIXES):
        return False
    # Skill runtime scripts (JS/TS) run in Toolbox only; SKILL.md files may be include_str!'d by crates/method tests.
    if path.startswith("crates/method/skills/") and not path.endswith(".md"):
        return False
    return True


def _needs_postgres(path: str) -> bool:
    if _matches_prefix(path, WIDE_PATHS):
        return True
    if is_plain_doc(path):
        return False
    return _matches_prefix(path, POSTGRES_PREFIXES)


def _needs_toolbox(path: str) -> bool:
    if _matches_prefix(path, WIDE_PATHS):
        return True
    if is_plain_doc(path):
        return False
    return _matches_prefix(path, TOOLBOX_PREFIXES)


def classify(files: Sequence[str], *, event: str = "pull_request") -> LaneDecision:
    cleaned = tuple(dict.fromkeys(p for raw in files if (p := _normalize(raw))))
    irreversible_paths = tuple(p for p in cleaned if _matches_prefix(p, IRREVERSIBLE_PREFIXES))

    if event != "pull_request":
        return LaneDecision(
            rust=True,
            postgres=True,
            toolbox=True,
            irreversible_paths=irreversible_paths,
            reason=f"full run ({event})",
        )

    if not cleaned:
        return LaneDecision(
            rust=True,
            postgres=True,
            toolbox=True,
            irreversible_paths=(),
            reason="fail-open (empty diff)",
        )

    return LaneDecision(
        rust=any(_needs_rust(p) for p in cleaned),
        postgres=any(_needs_postgres(p) for p in cleaned),
        toolbox=any(_needs_toolbox(p) for p in cleaned),
        irreversible_paths=irreversible_paths,
        reason=f"classified {len(cleaned)} changed path(s)",
    )


def changed_files_from_git(base: str, head: str) -> list[str] | None:
    """Return changed file paths between base and head, or None on git failure."""
    try:
        completed = subprocess.run(
            ["git", "diff", "--name-only", "--no-renames", "-z", base, head],
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    return [entry for entry in completed.stdout.split("\0") if entry.strip()]


def render_summary(decision: LaneDecision) -> str:
    lines = [
        "### CI Lanes",
        "",
        "| Lane | Run |",
        "| --- | --- |",
        f"| Rust | `{'run' if decision.rust else 'skip'}` |",
        f"| PostgreSQL seat | `{'run' if decision.postgres else 'skip'}` |",
        f"| Toolbox | `{'run' if decision.toolbox else 'skip'}` |",
        "",
        f"Reason: {decision.reason}.",
    ]
    if decision.irreversible_paths:
        shown = decision.irreversible_paths[:_MAX_SUMMARY_PATHS]
        remaining = len(decision.irreversible_paths) - len(shown)
        lines.extend([
            "",
            "> [!WARNING]",
            "> **Irreversible-surface paths changed (non-blocking notice)**",
            "> Review compatibility, migration immutability, and safety boundaries carefully:",
            *[f"> - `{path}`" for path in shown],
        ])
        if remaining > 0:
            lines.append(f"> - ... and {remaining} more")
    return "\n".join(lines) + "\n"


def _parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--event",
        default=os.environ.get("GITHUB_EVENT_NAME", "pull_request"),
        help="GitHub Actions event name (push, workflow_dispatch, pull_request)",
    )
    parser.add_argument("--base", default="HEAD^1", help="Base git revision for pull_request diffs")
    parser.add_argument("--head", default="HEAD", help="Head git revision for pull_request diffs")
    parser.add_argument("--stdin", action="store_true", help="Read changed file paths from stdin")
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = _parse_args(argv)
    if args.stdin:
        files: Sequence[str] = [line for line in sys.stdin.read().splitlines() if line.strip()]
    elif args.event == "pull_request":
        git_files = changed_files_from_git(args.base, args.head)
        if git_files is None:
            print(
                f"git diff {args.base} {args.head} failed; failing open to all lanes",
                file=sys.stderr,
            )
            files = ()
        else:
            files = git_files
    else:
        files = ()

    decision = classify(files, event=args.event)
    output_lines = "\n".join(f"{k}={v}" for k, v in decision.outputs().items()) + "\n"
    if output_path := os.environ.get("GITHUB_OUTPUT"):
        with open(output_path, "a", encoding="utf-8") as fh:
            fh.write(output_lines)
    if summary_path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary_path, "a", encoding="utf-8") as fh:
            fh.write(render_summary(decision))
    sys.stdout.write(output_lines)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
