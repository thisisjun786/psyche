#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Check the dependencies of every workspace crate.

Contracts sit at the bottom. Engines and the runtime use only them, so they
meet nowhere but in an application. The assembly kit adds to the runtime what
every application needs and names no engine. Every crate has to be listed in
ALLOWED."""

import argparse
import json
import os
import subprocess
import sys
from graphlib import CycleError, TopologicalSorter
from pathlib import Path

ALLOWED = {
    "psyche-runtime": {"psyche-types", "psyche-outlets", "psyche-loop", "psyche-permission", "psyche-record", "psyche-compact", "psyche-children"},
    "psyche-types": set(),
    "psyche-loop": {"psyche-types"},
    "psyche-outlets": {"psyche-types"},
    "psyche-permission": {"psyche-types", "psyche-outlets"},
    "psyche-model": {"psyche-types", "psyche-outlets"},
    "psyche-cognition": {"psyche-types", "psyche-outlets"},
    "psyche-world": {"psyche-types", "psyche-outlets"},
    "psyche-compact": {"psyche-types", "psyche-outlets"},
    "psyche-children": {"psyche-types", "psyche-outlets"},
    "psyche-behavior": {"psyche-types", "psyche-outlets"},
    "psyche-record": {"psyche-types", "psyche-outlets", "psyche-permission", "psyche-masking"},
    "psyche-tools": {"psyche-types", "psyche-outlets", "psyche-record"},
    "psyche-seat-pg": {"psyche-types", "psyche-outlets", "psyche-storage"},
    "psyche-recall-pg": {"psyche-outlets", "psyche-cognition", "psyche-storage"},
    "psyche-embed": {"psyche-outlets", "psyche-cognition"},
    "psyche-masking": set(),
    "psyche-contract": set(),
    "psyche-method": set(),
    "psyche-storage": set(),
    "psyche-mock-gateway": set(),
    "psyche-mind-cli": {"psyche-outlets", "psyche-model", "psyche-runtime", "psyche-cognition", "psyche-embed", "psyche-recall-pg"},
    "psyche-kit": {"psyche-types", "psyche-outlets", "psyche-permission", "psyche-record", "psyche-runtime", "psyche-tools"},
    "psyche-second-core": {"psyche-types", "psyche-outlets", "psyche-record", "psyche-runtime", "psyche-kit"},
    "psyche-core": {"psyche-kit", "psyche-types", "psyche-outlets", "psyche-model", "psyche-record", "psyche-permission", "psyche-runtime", "psyche-seat-pg", "psyche-tools", "psyche-cognition", "psyche-behavior", "psyche-world", "psyche-contract", "psyche-method", "psyche-storage", "psyche-embed", "psyche-recall-pg"},
}
REQUIRED = {"psyche-types", "psyche-loop", "psyche-outlets", "psyche-permission", "psyche-model", "psyche-record"}
# These never see one another. Adding such an edge to ALLOWED is an error too.
SEPARATE = {"psyche-behavior", "psyche-cognition", "psyche-world", "psyche-model", "psyche-storage", "psyche-method", "psyche-runtime"}
# A product with engines of its own uses the kit unchanged, and the second core
# proves it. Neither may bring one of these engines along.
WITHOUT_ENGINES = {"psyche-kit", "psyche-second-core"}
# Tests may use these. A normal or build dependency on them is still an error.
DEV_ONLY = {"psyche-core": {"psyche-mock-gateway"}, "psyche-kit": {"psyche-world"}}


def packages(root: Path) -> list[dict]:
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
        cwd=root, capture_output=True, text=True, check=True,
    )
    return json.loads(result.stdout)["packages"]


def core_dependencies(root: Path, workspace: list[dict]) -> list[str]:
    cores = (root / "core", root / "apps/psyche-core")
    errors = []
    seen = set()

    def inspect(group: list[dict]) -> None:
        for package in group:
            source = Path(package["manifest_path"]).parent.resolve()
            if source in seen or any(source.is_relative_to(core) for core in cores):
                continue
            seen.add(source)
            for dep in package["dependencies"]:
                if dep["name"] == "psyche-core":
                    alias = f" as {dep['rename']}" if dep["rename"] else ""
                    errors.append(f"{package['name']} -> psyche-core{alias}: remove the application dependency.")
                if not dep.get("path"):
                    continue
                target = Path(dep["path"]).resolve()
                if any(target.is_relative_to(core) for core in cores):
                    errors.append(
                        f"{package['name']} -> {dep['name']} ({dep['kind'] or 'normal'}): "
                        f"remove the dependency on {target.relative_to(root)}. The core assembles engines."
                    )

    inspect(workspace)
    # For independent workspaces such as replay, Cargo expands
    # renamed, inherited and target-specific dependencies.
    for directory, children, files in os.walk(root):
        here = Path(directory)
        children[:] = [d for d in children if d not in {".git", "target", "node_modules"} and here / d not in cores]
        if "Cargo.toml" in files and here != root and here not in seen:
            try:
                inspect(packages(here))
            except subprocess.CalledProcessError as error:
                errors.append(f"Cannot check {here.relative_to(root)}/Cargo.toml: {error.stderr.strip()}")
    return errors


def check_repo(root: Path) -> list[str]:
    root = root.resolve()
    workspace = packages(root)
    members = {pkg["name"]: pkg for pkg in workspace}
    paths = {name: Path(pkg["manifest_path"]).parent.resolve() for name, pkg in members.items()}
    errors = core_dependencies(root, workspace)
    for name in sorted(SEPARATE):
        for target in sorted(ALLOWED[name] & SEPARATE):
            errors.append(f"{name} -> {target}: remove this edge from ALLOWED. Only an application may join the two.")
    for name in sorted(WITHOUT_ENGINES):
        for target in sorted(ALLOWED[name] & (SEPARATE - {"psyche-runtime"})):
            errors.append(f"{name} -> {target}: remove this edge from ALLOWED. A product brings its own engines.")
    for name in sorted(members.keys() - ALLOWED.keys()):
        errors.append(f"{name}: list this crate in ALLOWED with the workspace crates it may use.")
    for name, allowed in ALLOWED.items():
        if name not in members:
            if name in REQUIRED:
                errors.append(f"Add {name} to the Cargo workspace members.")
            continue
        for dep in members[name]["dependencies"]:
            # Cargo keeps the original package name even for a renamed import.
            target = dep["name"]
            path = dep.get("path")
            if path and Path(path).resolve() == paths.get(target):
                if target in allowed:
                    continue
                if target in DEV_ONLY.get(name, ()) and dep["kind"] == "dev":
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
