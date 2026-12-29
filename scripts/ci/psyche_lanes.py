#!/usr/bin/env python3
"""Classify changed files into Psyche CI lanes and flag irreversible paths.

    python3 scripts/ci/psyche_lanes.py --event pull_request --base HEAD^1 --head HEAD

On `push` and `workflow_dispatch`, every execution lane (`rust`, `rust_workspace`,
`rust_kits_icarus`, `rust_kits_storage`, `postgres`, `toolbox`) evaluates to `true`.
On `pull_request`, paths are classified against the domain table below, failing open
to all `true` when the diff is empty or unavailable.
"""

from __future__ import annotations

import argparse
import json
import os
import re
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

TOOLCHAIN_WIDE_FILES: tuple[str, ...] = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
)

RUST_EXCLUDED_PREFIXES: tuple[str, ...] = (
    ".design-map/",
    ".github/workflows/",
    "tests/ci/",
    "scripts/ci/",
)
RUST_EXCLUDED_FILES: frozenset[str] = frozenset({
    ".github/psyche-crossings.txt",
    ".github/ci-stages.yml",
})

RUST_KITS_ICARUS_ONLY_PREFIXES: tuple[str, ...] = (
    "tests/icarus-replay/",
    "tests/icarus-kit/",
)

RUST_KITS_STORAGE_ONLY_PREFIXES: tuple[str, ...] = (
    "tests/seat-kit/",
    "tests/moirai-kit/",
    "tests/ledger-kit/",
)

STANDALONE_KIT_PREFIXES: tuple[str, ...] = (
    *RUST_KITS_ICARUS_ONLY_PREFIXES,
    *RUST_KITS_STORAGE_ONLY_PREFIXES,
)

RUST_KITS_ICARUS_PREFIXES: tuple[str, ...] = (
    *RUST_KITS_ICARUS_ONLY_PREFIXES,
    *TOOLCHAIN_WIDE_FILES,
    *WIDE_PATHS,
)

RUST_KITS_STORAGE_PREFIXES: tuple[str, ...] = (
    *RUST_KITS_STORAGE_ONLY_PREFIXES,
    "crates/storage/",
    "crates/seat-pg/",
    "crates/recall-pg/",
    *TOOLCHAIN_WIDE_FILES,
    *WIDE_PATHS,
)

TOOLBOX_PREFIXES: tuple[str, ...] = (
    "crates/method/",
    *WIDE_PATHS,
)

# Direct DB/storage/cognition paths on PRs; indirect transitive crates are
# validated on main pushes and guarded by scope-canary.yml.
POSTGRES_PREFIXES: tuple[str, ...] = (
    "crates/storage/",
    "crates/seat-pg/",
    "crates/recall-pg/",
    "crates/cognition/",
    "crates/mind-cli/",
    "apps/psyche-core/Cargo.toml",
    "apps/psyche-core/src/bundle.rs",
    "apps/psyche-core/src/database.rs",
    "apps/psyche-core/src/live.rs",
    "apps/psyche-core/src/maintenance.rs",
    "apps/psyche-core/src/product.rs",
    "apps/psyche-core/src/release.rs",
    "apps/psyche-core/src/service.rs",
    "apps/psyche-core/src/seat.rs",
    "apps/psyche-core/src/seat/",
    "apps/psyche-core/src/update.rs",
    "apps/psyche-core/tests/gateway_keys.rs",
    "apps/psyche-core/tests/maintenance.rs",
    "apps/psyche-core/tests/safety.rs",
    "apps/psyche-core/tests/safety/",
    "apps/psyche-core/tests/update.rs",
    "apps/psyche-core/tests/update.sh",
    "scripts/release/",
    "tests/seat-kit/",
    *TOOLCHAIN_WIDE_FILES,
    *WIDE_PATHS,
)

IRREVERSIBLE_PREFIXES: tuple[str, ...] = (
    ".github/workflows/",
    ".design-map/POLICY.md",
    "deny.toml",
    "crates/storage/postgres/migrations/",
    "crates/storage/migrations/",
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
    rust_workspace: bool
    rust_kits_icarus: bool
    rust_kits_storage: bool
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
            "rust_workspace": str(self.rust_workspace).lower(),
            "rust_kits_icarus": str(self.rust_kits_icarus).lower(),
            "rust_kits_storage": str(self.rust_kits_storage).lower(),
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


def _needs_rust_workspace(path: str) -> bool:
    if _matches_prefix(path, WIDE_PATHS):
        return True
    if is_plain_doc(path):
        return False
    if path in RUST_EXCLUDED_FILES:
        return False
    if _matches_prefix(path, RUST_EXCLUDED_PREFIXES):
        return False
    if _matches_prefix(path, STANDALONE_KIT_PREFIXES):
        return False
    # Toolbox runs skill scripts (JS/TS) and crates/method/tests/shipped.rs, which reads them; SKILL.md files may be include_str!'d by crates/method tests.
    if path.startswith("crates/method/skills/") and not path.endswith(".md"):
        return False
    return True


def _needs_rust_kits_icarus(path: str) -> bool:
    if _matches_prefix(path, WIDE_PATHS):
        return True
    if is_plain_doc(path):
        return False
    return _matches_prefix(path, RUST_KITS_ICARUS_PREFIXES)


def _needs_rust_kits_storage(path: str) -> bool:
    if _matches_prefix(path, WIDE_PATHS):
        return True
    if is_plain_doc(path):
        return False
    return _matches_prefix(path, RUST_KITS_STORAGE_PREFIXES)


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
            rust_workspace=True,
            rust_kits_icarus=True,
            rust_kits_storage=True,
            postgres=True,
            toolbox=True,
            irreversible_paths=irreversible_paths,
            reason=f"full run ({event})",
        )

    if not cleaned:
        return LaneDecision(
            rust=True,
            rust_workspace=True,
            rust_kits_icarus=True,
            rust_kits_storage=True,
            postgres=True,
            toolbox=True,
            irreversible_paths=(),
            reason="fail-open (empty diff)",
        )

    rust_workspace = any(_needs_rust_workspace(p) for p in cleaned)
    rust_kits_icarus = any(_needs_rust_kits_icarus(p) for p in cleaned)
    rust_kits_storage = any(_needs_rust_kits_storage(p) for p in cleaned)
    return LaneDecision(
        rust=rust_workspace or rust_kits_icarus or rust_kits_storage,
        rust_workspace=rust_workspace,
        rust_kits_icarus=rust_kits_icarus,
        rust_kits_storage=rust_kits_storage,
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


def canary_paths(paths: list[str], manifest: str | os.PathLike[str]) -> tuple[str, ...]:
    """Recover the PR diff from the pinned Scope Canary merge manifest.

    The collector sends diff-tree -m output, which can include changes from
    main since the PR branched. Its CLI passes only the path list on stdin.
    """
    with open(manifest, encoding="utf-8") as stream:
        merges = json.load(stream)
    candidates = [row["sha"] for row in merges if row["paths"] == paths]
    if not candidates:
        raise ValueError("Scope Canary input does not match the merge manifest")
    # Repeated changes to the same files can share a path list.
    diffs = set()
    for sha in candidates:
        if not re.fullmatch(r"[0-9a-f]{40}", sha):
            raise ValueError("Invalid Scope Canary commit")
        files = changed_files_from_git(f"{sha}^1", sha)
        if files is None:
            raise ValueError(f"Cannot read first-parent diff for {sha}")
        diffs.add(tuple(files))
    if len(diffs) != 1:
        raise ValueError("Ambiguous first-parent diffs for Scope Canary input")
    return diffs.pop()


def render_summary(decision: LaneDecision) -> str:
    lines = [
        "### CI Lanes",
        "",
        "| Lane | Run |",
        "| --- | --- |",
        f"| Rust workspace | `{'run' if decision.rust_workspace else 'skip'}` |",
        f"| Rust kits (icarus) | `{'run' if decision.rust_kits_icarus else 'skip'}` |",
        f"| Rust kits (storage) | `{'run' if decision.rust_kits_storage else 'skip'}` |",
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
        paths = [line for line in sys.stdin.read().splitlines() if line.strip()]
        manifest = os.environ.get("MERGES_JSON")
        files: Sequence[str] = canary_paths(paths, manifest) if manifest else paths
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
