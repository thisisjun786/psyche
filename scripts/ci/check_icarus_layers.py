#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Check the dependencies of every workspace crate.

Contracts sit at the bottom. The modules use only them, so no module uses another and no
cycle can run through two. They meet nowhere but in an application or the umbrella, which
only names them. A PostgreSQL adapter joins the one module it serves to storage. Inside the
kernel, use goes one way: permission, Icarus, kit. The assembly kit adds to the runtime what
every application needs and names no engine. Every crate has to be listed in ALLOWED and
has one place: a module, an adapter, the Core Slot or an application."""

import argparse
import json
import os
import subprocess
import sys
from graphlib import CycleError, TopologicalSorter
from pathlib import Path

ALLOWED = {
    "psys-runtime": {"psys-types", "psys-outlets", "psys-loop", "psys-permission", "psys-session-journal"},
    "psys-harness": {"psys-types", "psys-outlets"},
    "psys-types": set(),
    "psys-loop": {"psys-types"},
    "psys-outlets": {"psys-types"},
    "psys-permission": {"psys-types", "psys-outlets"},
    "psys-model": {"psys-types", "psys-outlets"},
    "psys-model-relay": {"psys-types", "psys-outlets", "psys-model"},
    "psys-cognition": {"psys-types", "psys-outlets"},
    "psys-world": {"psys-types", "psys-outlets"},
    "psys-behavior": {"psys-types", "psys-outlets"},
    "psys-session-journal": {"psys-types", "psys-outlets", "psys-permission", "psys-masking"},
    "psys-tools": {"psys-types", "psys-outlets", "psys-session-journal", "psys-contract"},
    "psys-ledger-pg": {"psys-types", "psys-outlets", "psys-storage"},
    "psys-corpus": {"psys-types", "psys-outlets"},
    "psys-corpus-pg": {"psys-types", "psys-outlets", "psys-corpus", "psys-storage"},
    "psys-session-journal-pg": {"psys-types", "psys-outlets", "psys-session-journal", "psys-storage"},
    "psys-recall-pg": {"psys-outlets", "psys-cognition", "psys-storage"},
    "psys-connector-runner": set(),
    "psys-ingest": {"psys-connector-runner"},
    "psys-ingest-pg": {"psys-ingest", "psys-storage"},
    "psys-embed": {"psys-outlets"},
    "psys-capture": {"psys-types", "psys-outlets", "psys-connector-runner"},
    "psys-capture-pg": {"psys-types", "psys-outlets", "psys-capture", "psys-storage"},
    "psys-masking": set(),
    "psys-contract": set(),
    "psys-method": {"psys-types", "psys-outlets"},
    "psys-pack-coding": {"psys-method"},
    "psys-pack-general": {"psys-method"},
    "psys-storage": {"psys-contract"},
    "psys-fleet": set(),
    "psys-fleet-pg": {"psys-fleet", "psys-storage"},
    "psys-surface": {"psys-outlets"},
    "psys-surface-browser": {"psys-outlets", "psys-surface"},
    "psys-git-sync": set(),
    "psys-mock-gateway": set(),
    "psys-mind-cli": {"psys-outlets", "psys-model", "psys-runtime", "psys-cognition", "psys-embed", "psys-recall-pg"},
    "psys-kit": {"psys-types", "psys-outlets", "psys-contract", "psys-permission", "psys-session-journal", "psys-runtime", "psys-tools"},
    "psys-channel": {"psys-outlets"},
    "psys-channel-telegram": {"psys-outlets", "psys-channel"},
    "psys-channel-mail": {"psys-outlets", "psys-channel"},
    "psys-backend": {"psys-types", "psys-outlets", "psys-permission", "psys-channel"},
    "psys-second-core": {"psys-harness", "psys-types", "psys-outlets", "psys-session-journal", "psys-runtime", "psys-kit", "psys-backend"},
    "psyche-system": {"psys-tools", "psys-embed", "psys-model-relay", "psys-capture-pg", "psys-corpus-pg", "psys-ingest-pg", "psys-recall-pg", "psys-corpus", "psys-channel", "psys-channel-telegram", "psys-channel-mail", "psys-harness", "psys-capture", "psys-fleet", "psys-fleet-pg", "psys-git-sync", "psys-types", "psys-outlets", "psys-contract", "psys-permission", "psys-backend", "psys-kit", "psys-session-journal", "psys-session-journal-pg", "psys-ledger-pg", "psys-runtime", "psys-behavior", "psys-cognition", "psys-world", "psys-storage", "psys-method", "psys-pack-coding", "psys-pack-general", "psys-model", "psys-surface", "psys-surface-browser", "psys-connector-runner", "psys-ingest"},
    "psys": {"psys-channel-telegram", "psys-channel-mail", "psys-connector-runner", "psys-ingest", "psys-ingest-pg", "psys-capture", "psys-capture-pg", "psys-surface", "psys-surface-browser", "psys-harness", "psys-fleet", "psys-git-sync", "psys-backend", "psys-kit", "psys-types", "psys-outlets", "psys-model", "psys-model-relay", "psys-session-journal", "psys-session-journal-pg", "psys-permission", "psys-runtime", "psys-ledger-pg", "psys-tools", "psys-cognition", "psys-behavior", "psys-world", "psys-contract", "psys-method", "psys-pack-coding", "psys-pack-general", "psys-storage", "psys-embed", "psys-recall-pg", "psys-corpus", "psys-corpus-pg"},
}
REQUIRED = {"psys-types", "psys-loop", "psys-outlets", "psys-permission", "psys-model", "psys-session-journal"}
# The packages of each module. Those of two modules never see one another, not even in
# tests. Adding such an edge to ALLOWED or DEV_ONLY is an error too. The Core Slot has no
# entry here, because contracts are for everyone. KERNEL_ORDER and CORE_SLOT hold it.
MODULES = {
    "Icarus": {"psys-runtime", "psys-loop", "psys-session-journal", "psys-tools", "psys-masking"},
    "Daedalus": {"psys-harness"},
    "Clotho": {"psys-world"},
    "Lachesis": {"psys-behavior"},
    "Atropos": {"psys-cognition"},
    "Mnemosyne": {"psys-storage", "psys-corpus"},
    "Themis": {"psys-method", "psys-pack-coding", "psys-pack-general"},
    "Rhea": {"psys-model", "psys-model-relay", "psys-embed", "psys-mock-gateway"},
    "Theia": {"psys-surface", "psys-surface-browser", "psys-capture"},
    "Phoebe": {"psys-fleet"},
    "Tethys": {"psys-channel", "psys-channel-telegram", "psys-channel-mail", "psys-ingest"},
    # Parts that stand alone. Git sync uses nothing, and Tethys and Theia share the runner.
    "Git sync": {"psys-git-sync"},
    "connector runner": {"psys-connector-runner"},
}
SEPARATE = {package: module for module, members in MODULES.items() for package in members}
# The one way out of a module that is no contract.
SHARED = {("Tethys", "psys-connector-runner"), ("Theia", "psys-connector-runner")}
# Each PostgreSQL adapter and the packages it serves, beside storage, which owns the tables.
ADAPTERS = {
    "psys-ledger-pg": set(), "psys-session-journal-pg": {"psys-session-journal"},
    "psys-corpus-pg": {"psys-corpus"}, "psys-recall-pg": {"psys-cognition"}, "psys-fleet-pg": {"psys-fleet"},
    "psys-capture-pg": {"psys-capture"}, "psys-ingest-pg": {"psys-ingest"},
}
CONTRACTS = {"psys-types", "psys-outlets", "psys-contract"}
# Each group may be used only by those after it.
KERNEL_ORDER = [CONTRACTS, {"psys-permission"}, MODULES["Icarus"], {"psys-kit"}]
# The parts of the Core Slot, and the packages of modules that each may use as an option.
CORE_SLOT = {**dict.fromkeys(CONTRACTS | {"psys-permission"}, frozenset()),
             "psys-kit": {"psys-tools"}, "psys-backend": {"psys-channel"}}
APPLICATIONS = {"psys", "psys-mind-cli", "psys-second-core", "psyche-system"}
# The modules of the kernel. A core of any product may use them.
KERNEL = MODULES["Icarus"] | MODULES["Daedalus"]
# A product with engines of its own uses the kit unchanged, and the second core
# proves it. Neither may bring one of these engines along.
WITHOUT_ENGINES = {"psys-kit", "psys-second-core"}
# Tests may use these. A normal or build dependency on them is still an error.
DEV_ONLY = {"psys": {"psys-mock-gateway"}, "psyche-system": {"psys-mock-gateway"}, "psys-kit": {"psys-world"},
            # The tests share the story that files have to pass too.
            "psys-session-journal-pg": {"psys-permission"},
            # Their tests deliver through the real ledger.
            "psys-channel-telegram": {"psys-backend", "psys-types"}, "psys-channel-mail": {"psys-backend", "psys-types"},
            # The store knows only rows. Its tests fill them with the real parts.
            "psys-ledger-pg": {"psys-backend"},
            # The example in its guide runs a connector.
            "psys-ingest-pg": {"psys-connector-runner"},
            "psys-capture-pg": {"psys-connector-runner"},
            "psys-pack-coding": {"psys-types"},
            # Moving work needs a store, and `packs:` needs methods. Only the tests of the second core supply them.
            "psys-second-core": {"psys-fleet", "psys-contract", "psys-storage", "psys-method", "psys-pack-coding", "psys-pack-general", "psys-git-sync"}}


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


def check_list() -> list[str]:
    """Judge the lists themselves, so that no exception can join two modules."""
    errors = []
    for name in sorted(ALLOWED):
        places = [name in place for place in (SEPARATE, ADAPTERS, CORE_SLOT, APPLICATIONS)]
        if sum(places) != 1:
            errors.append(f"{name}: give this crate one place in MODULES, ADAPTERS, CORE_SLOT or APPLICATIONS.")
    for name, module in sorted(SEPARATE.items()):
        for target in sorted(ALLOWED[name] | DEV_ONLY.get(name, set())):
            if SEPARATE.get(target, module) != module and (module, target) not in SHARED:
                errors.append(f"{name} -> {target}: remove this edge from ALLOWED. Only an application may join the two.")
            elif target in ADAPTERS or target in APPLICATIONS:
                errors.append(f"{name} -> {target}: remove this edge from ALLOWED. A module knows no adapter and no application.")
    for name, served in sorted(ADAPTERS.items()):
        for target in sorted(ALLOWED[name] - served - {"psys-storage"} - CONTRACTS):
            errors.append(f"{name} -> {target}: remove this edge from ALLOWED. An adapter joins one module to storage.")
    rank = {name: place for place, group in enumerate(KERNEL_ORDER) for name in group}
    for name in sorted(rank):
        for target in sorted(ALLOWED[name] | DEV_ONLY.get(name, set())):
            if rank.get(target, 0) > rank[name]:
                errors.append(f"{name} -> {target}: remove this edge from ALLOWED. "
                              "The kernel is used one way: permission, Icarus, kit.")
    for name in sorted(WITHOUT_ENGINES):
        for target in sorted(ALLOWED[name] & (SEPARATE.keys() - KERNEL)):
            errors.append(f"{name} -> {target}: remove this edge from ALLOWED. A product brings its own engines.")
    return errors


def check_repo(root: Path) -> list[str]:
    root = root.resolve()
    workspace = packages(root)
    members = {pkg["name"]: pkg for pkg in workspace}
    paths = {name: Path(pkg["manifest_path"]).parent.resolve() for name, pkg in members.items()}
    errors = core_dependencies(root, workspace)
    errors += check_list()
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
                    if target in CORE_SLOT.get(name, ()) and not dep["optional"] and dep["kind"] is None:
                        errors.append(f"{name} -> {target}: make it optional. A core can leave this part out.")
                    continue
                if target in DEV_ONLY.get(name, ()) and dep["kind"] == "dev":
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
