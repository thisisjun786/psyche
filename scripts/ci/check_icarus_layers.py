#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
"""Check the direct dependencies of required and optional Icarus crates."""

import argparse
import json
import subprocess
import sys
from graphlib import CycleError, TopologicalSorter
from pathlib import Path

ALLOWED = {
    "psyche-runtime": {"psyche-types", "psyche-outlets", "psyche-loop", "psyche-permission", "psyche-record", "psyche-model", "psyche-compact", "psyche-children"},
    "psyche-types": set(),
    "psyche-loop": {"psyche-types"},
    "psyche-outlets": {"psyche-types"},
    "psyche-permission": {"psyche-types", "psyche-outlets"},
    "psyche-model": {"psyche-types", "psyche-outlets"},
    "psyche-compact": {"psyche-types", "psyche-outlets"},
    "psyche-children": {"psyche-types", "psyche-outlets"},
    "psyche-behavior": {"psyche-types", "psyche-outlets"},
    "psyche-record": {"psyche-types", "psyche-outlets", "psyche-permission", "psyche-masking"},
}
OPTIONAL = {"psyche-compact", "psyche-children", "psyche-behavior", "psyche-runtime"}


def check_repo(root: Path) -> list[str]:
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
        cwd=root, capture_output=True, text=True, check=True,
    )
    metadata = json.loads(result.stdout)
    members = {pkg["name"]: pkg for pkg in metadata["packages"]}
    paths = {name: Path(pkg["manifest_path"]).parent.resolve() for name, pkg in members.items()}
    errors = []
    for name, allowed in ALLOWED.items():
        if name not in members:
            if name not in OPTIONAL:
                errors.append(f"Add {name} to the Cargo workspace members.")
            continue
        for dep in members[name]["dependencies"]:
            # Cargo keeps the original package name even for a renamed import.
            target = dep["name"]
            path = dep.get("path")
            if path and target in allowed and Path(path).resolve() == paths.get(target):
                continue
            if (not path and target not in members and dep["source"] is not None
                    and name not in {"psyche-types", "psyche-loop"}):
                continue
            kind = dep["kind"] or "normal"
            alias = f" as {dep['rename']}" if dep["rename"] else ""
            errors.append(
                f"{name} -> {target}{alias} ({kind}): remove this dependency. "
                f"Allowed workspace paths: {', '.join(sorted(allowed)) or 'none'}."
            )

    # Include paths back through masking, even for cycles Cargo permits in tests.
    graph = {}
    pending = list(ALLOWED)
    while pending:
        name = pending.pop()
        if name in graph or name not in members:
            continue
        graph[name] = [
            dep["name"] for dep in members[name]["dependencies"]
            if dep.get("path") and Path(dep["path"]).resolve() == paths.get(dep["name"])
        ]
        pending.extend(graph[name])
    try:
        TopologicalSorter(graph).prepare()
    except CycleError as exc:
        errors.append("Break dependency cycle: " + " -> ".join(reversed(exc.args[1])))
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    args = parser.parse_args()
    try:
        errors = check_repo(args.root)
    except subprocess.CalledProcessError as exc:
        errors = [f"Fix the workspace so cargo metadata succeeds: {exc.stderr.strip()}"]
    except (OSError, json.JSONDecodeError) as exc:
        errors = [f"Check Cargo and the workspace root: {exc}"]
    for error in errors:
        print(error, file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
