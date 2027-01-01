#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Check the dependencies of every workspace crate.

Contracts sit at the bottom. The modules use only them, so no module uses another and no
cycle can run through two. They meet nowhere but in an application or the umbrella, which
only names them. A PostgreSQL adapter joins the one module it serves to storage. Inside the
kernel, use goes one way: permission, Icarus, kit. The assembly kit adds to the runtime what
every application needs and names no engine. Every crate has to be listed in
contracts/module-graph.json and has one place in its invariants: a module, an adapter, the
Core Slot or an application."""

import argparse
import json
import os
import subprocess
import sys
from graphlib import CycleError, TopologicalSorter
from pathlib import Path

GRAPH = "contracts/module-graph.json"
CONTRACTS = {"psys-types", "psys-outlets", "psys-contract"}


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
                if dep["name"] == "psys":
                    alias = f" as {dep['rename']}" if dep["rename"] else ""
                    errors.append(f"{package['name']} -> psys{alias}: remove the application dependency.")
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


def listed_crates(graph: dict) -> dict[str, dict]:
    return {name: crate for module in graph["modules"].values() for name, crate in module["crates"].items()}


def check_list(graph: dict) -> list[str]:
    """Judge the list itself, so that no exception can join two modules."""
    errors = []
    listed = listed_crates(graph)
    rules = graph["invariants"]
    uses = {name: set(crate["uses"]) for name, crate in listed.items()}
    with_tests = {name: uses[name] | set(crate.get("tests_use", ())) for name, crate in listed.items()}
    modules = {module: set(crates) for module, crates in rules["separate_modules"].items()}
    separate = {name: module for module, crates in modules.items() for name in crates}
    adapters, core_slot, applications = rules["adapters"], rules["core_slot"], rules["applications"]

    def refuse(name: str, target: str, why: str) -> None:
        errors.append(f"{name} -> {target}: remove this edge from {GRAPH}. {why}")

    for name in sorted(listed):
        places = [*(name in crates for crates in modules.values()),
                  name in adapters, name in core_slot, name in applications]
        if sum(places) != 1:
            errors.append(f"{name}: give this crate one place in the invariants of {GRAPH}: "
                          "separate_modules, adapters, core_slot or applications.")
    for name, module in sorted(separate.items()):
        for target in sorted(with_tests[name]):
            if separate.get(target, module) != module and module not in rules["shared_crates"].get(target, ()):
                refuse(name, target, "Only an application may join the two.")
            elif target in adapters or target in applications:
                refuse(name, target, "A module knows no adapter and no application.")
    for name, served in sorted(adapters.items()):
        for target in sorted(uses[name] - set(served) - {"psys-storage"} - CONTRACTS):
            refuse(name, target, "An adapter joins one module to storage.")
    # Each group may be used only by those after it.
    order = [CONTRACTS, {"psys-permission"}, modules["Icarus"], {"psys-kit"}]
    rank = {name: place for place, group in enumerate(order) for name in group}
    for name in sorted(rank):
        for target in sorted(with_tests[name]):
            if rank.get(target, 0) > rank[name]:
                refuse(name, target, "The kernel is used one way: permission, Icarus, kit.")
    # A product with engines of its own uses the kit unchanged, and the second core proves it.
    # Neither may bring an engine along. A core of any product may use the kernel.
    kernel = modules["Icarus"] | modules["Daedalus"]
    for name in sorted(rules["without_engines"]):
        for target in sorted(uses[name] & (separate.keys() - kernel)):
            refuse(name, target, "A product brings its own engines.")
    return errors


def check_repo(root: Path) -> list[str]:
    root = root.resolve()
    workspace = packages(root)
    members = {pkg["name"]: pkg for pkg in workspace}
    paths = {name: Path(pkg["manifest_path"]).parent.resolve() for name, pkg in members.items()}
    errors = core_dependencies(root, workspace)
    graph = json.loads((root / GRAPH).read_text(encoding="utf-8"))
    errors += check_list(graph)
    listed = listed_crates(graph)
    uses = {name: set(crate["uses"]) for name, crate in listed.items()}
    required, options = set(graph["invariants"]["required_crates"]), graph["invariants"]["core_slot"]
    for name in sorted(members.keys() - listed.keys()):
        errors.append(f"{name}: list this crate in {GRAPH} with the workspace crates it may use.")
    for name, allowed in uses.items():
        if name not in members:
            if name in required:
                errors.append(f"Add {name} to the Cargo workspace members.")
            continue
        if paths[name] != root / listed[name]["path"]:
            errors.append(f"{name}: write its folder {paths[name].relative_to(root)} in {GRAPH}.")
        for dep in members[name]["dependencies"]:
            # Cargo keeps the original package name even for a renamed import.
            target = dep["name"]
            path = dep.get("path")
            if path and Path(path).resolve() == paths.get(target):
                if target in allowed:
                    if target in options.get(name, ()) and not dep["optional"] and dep["kind"] is None:
                        errors.append(f"{name} -> {target}: make it optional. A core can leave this part out.")
                    continue
                if target in listed[name].get("tests_use", ()) and dep["kind"] == "dev":
                    continue
            if (not path and target not in members and dep["source"] is not None
                    and name not in {"psys-types", "psys-loop"}):
                continue
            kind = dep["kind"] or "normal"
            alias = f" as {dep['rename']}" if dep["rename"] else ""
            errors.append(
                f"{name} -> {target}{alias} ({kind}): remove this dependency. "
                f"Allowed workspace paths: {', '.join(sorted(allowed)) or 'none'}."
            )

    # Include paths back through masking, even for cycles Cargo permits in tests.
    edges = {}
    pending = list(listed)
    while pending:
        name = pending.pop()
        if name in edges or name not in members:
            continue
        edges[name] = [
            dep["name"] for dep in members[name]["dependencies"]
            if dep.get("path") and Path(dep["path"]).resolve() == paths.get(dep["name"])
        ]
        pending.extend(edges[name])
    try:
        TopologicalSorter(edges).prepare()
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
