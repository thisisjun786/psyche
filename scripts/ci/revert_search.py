"""Identify a single failing merge using read-only Git queries and caller-supplied evidence."""

from __future__ import annotations

import re
import subprocess
from collections.abc import Callable


class Unproved(ValueError):
    """The available evidence does not justify an automatic rollback."""


def _git(*args: str) -> bytes:
    try:
        return subprocess.run(
            ["git", "--no-replace-objects", *args], capture_output=True, check=True, timeout=60
        ).stdout
    except (OSError, subprocess.SubprocessError) as error:
        raise Unproved(f"Cannot verify repository history with git {args[0]}.") from error


def _changes(base: str, head: str) -> dict[bytes, bytes]:
    # Raw entries include both modes and blob IDs. Disabling renames exposes both paths.
    raw = _git("diff-tree", "-r", "--raw", "--no-abbrev", "--no-commit-id", "--no-renames",
               "--no-ext-diff", "--no-textconv", "--ignore-submodules=none", "-z", base, head, "--")
    entries = raw.split(b"\0")[:-1]
    return dict(zip(entries[1::2], entries[::2], strict=True))


def _parents(path: bytes):
    while b"/" in path:
        path = path.rsplit(b"/", 1)[0]
        yield path


def search(green: str, tip: str, probe: Callable[[str], str], failure: str) -> str:
    """Return the culprit SHA or raise Unproved. A trusted probe returns '' on success.

    The caller must isolate any test execution and check the proposed revert in CI.
    Git can establish path and ancestry independence, not semantic independence.
    """
    if not failure or not failure.strip():
        raise Unproved("Missing failure signature.")
    if not all(re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", sha) for sha in (green, tip)):
        raise Unproved("Supply full commit SHAs for green and tip.")
    if _git("rev-parse", "--is-shallow-repository").strip() != b"false":
        raise Unproved("Search requires a full checkout.")

    history = _git("rev-list", "--first-parent", "--parents", "--reverse", f"{green}..{tip}", "--")
    merges = [line.split() for line in history.decode("ascii").splitlines()]
    if not merges or merges[0][1:2] != [green] or merges[-1][0] != tip:
        raise Unproved("Green must precede tip on the first-parent chain.")
    if any(len(row) != 3 for row in merges):
        raise Unproved("Expected only two-parent merges after green.")

    if probe(green) != "":
        raise Unproved("The last green also fails. This is not caused by a merge.")
    results = [probe(sha) for sha, _, _ in merges]
    if failure not in results:
        raise Unproved("The failure did not reproduce.")
    index = results.index(failure)
    if any(result != "" for result in results[:index]) or any(result != failure for result in results[index:]):
        raise Unproved("Unstable results or multiple failure signatures.")
    culprit = merges[index][0]
    if probe(culprit) != failure:
        raise Unproved("The candidate did not repeat the same failure.")

    passed = {green, *(row[0] for row in merges[:index])}
    touched = set()
    directories = set()
    for sha, parent, side in merges[index:]:
        changes = _changes(parent, sha)
        if not changes:
            raise Unproved("Empty merge cannot establish an independent change.")
        if sha == culprit:
            if any(b"migrations" in path.lower().split(b"/") for path in changes):
                raise Unproved("A store migration requires manual repair.")
            touched = set(changes)
            directories = {directory for path in touched for directory in _parents(path)}
        elif any(path in touched or path in directories or touched.intersection(_parents(path)) for path in changes):
            raise Unproved("The revert conflicts with other merges.")

        # A side already containing a suspect merge cannot rule out a dependency.
        bases = _git("merge-base", "--all", parent, side).decode("ascii").split()
        if len(bases) != 1 or bases[0] not in passed or (sha == culprit and bases[0] != green):
            raise Unproved("Ambiguous PR base or dependency on another merge.")
        if _changes(bases[0], side) != changes:
            raise Unproved("Merge resolution differs from the isolated PR changes.")
        if sha == culprit:
            if probe(side) != failure:
                raise Unproved("Several merges cause it together or the PR alone fails differently.")
        elif probe(side) != "":
            raise Unproved("A later PR also fails independently.")
    return culprit
