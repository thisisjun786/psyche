#!/usr/bin/env python3
"""Validate contracts/module-graph.json and cross-module dependencies.

    python3 scripts/ci/check_module_graph.py [--repo <checkout>]
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

GRAPH_PATH = "contracts/module-graph.json"
EXPECTED_MODULES = frozenset({
    "apps",
    "assembly-kit",
    "behavior-engine",
    "capture",
    "channel",
    "channel-adapters",
    "cognition-engine",
    "connector-runner",
    "contracts",
    "core",
    "fleet",
    "fleet-postgres",
    "git-sync",
    "harness",
    "icarus",
    "ingest",
    "method-engine",
    "mock-gateway",
    "packs",
    "postgres-ingest",
    "postgres-seat",
    "second-core",
    "storage-engine",
    "surface",
    "umbrella",
    "world-engine",
})

_SCRIPT_SCANS = (
    ("contracts", "contracts/host", ("*.mjs", "*.ts")),
)
_IMPORT_RE = re.compile(
    r"""(?:import|export)\s+(?:type\s+)?(?:[^"'();]*?\s+from\s+)?["'](\.[^"']+)["']"""
    r"""|import\s*\(\s*["'](\.[^"']+)["']\s*\)"""
)


def _find_cycle(graph: dict[str, list[str]]) -> list[str] | None:
    state: dict[str, int] = {}
    stack: list[str] = []

    def dfs(node: str) -> list[str] | None:
        state[node] = 1
        stack.append(node)
        for dep in graph.get(node, ()):
            dep_state = state.get(dep, 0)
            if dep_state == 1:
                start = stack.index(dep)
                return [*stack[start:], dep]
            if dep_state == 0:
                found = dfs(dep)
                if found:
                    return found
        stack.pop()
        state[node] = 2
        return None

    for node in sorted(graph):
        if state.get(node, 0) == 0:
            cycle = dfs(node)
            if cycle:
                return cycle
    return None


def _module_for_path(repo: Path, target: Path, path_map: dict[str, str]) -> str | None:
    try:
        rel = target.resolve().relative_to(repo.resolve())
    except ValueError:
        return None
    for candidate in (rel, *rel.parents):
        if owner := path_map.get(candidate.as_posix()):
            return owner
    return None


def _cargo_path_deps(data: dict, directory: Path, inherited: dict[str, Path]) -> list[tuple[str, Path]]:
    paths = []
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        for name, spec in data.get(section, {}).items():
            if not isinstance(spec, dict):
                continue
            if spec.get("workspace") is True and name in inherited:
                paths.append((section, inherited[name]))
            elif "path" in spec:
                paths.append((section, directory / spec["path"]))
    for cfg in data.get("target", {}).values():
        paths.extend(_cargo_path_deps(cfg, directory, inherited))
    return paths


def check_repo(repo: Path) -> list[str]:
    graph_file = repo / GRAPH_PATH
    if not graph_file.is_file():
        return [f"{GRAPH_PATH}: file is missing"]
    try:
        data = json.loads(graph_file.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        return [f"{GRAPH_PATH}: invalid JSON: {exc}"]

    modules = data.get("modules")
    if not isinstance(modules, dict):
        return [f"{GRAPH_PATH}: 'modules' must be an object"]

    errors: list[str] = []
    actual_names = frozenset(modules.keys())
    if actual_names != EXPECTED_MODULES:
        missing = sorted(EXPECTED_MODULES - actual_names)
        extra = sorted(actual_names - EXPECTED_MODULES)
        if missing:
            errors.append(f"{GRAPH_PATH}: missing module(s): {', '.join(missing)}")
        if extra:
            errors.append(f"{GRAPH_PATH}: unexpected module(s): {', '.join(extra)}")

    allowed: dict[str, list[str]] = {}
    with_dev: dict[str, list[str]] = {}
    path_map: dict[str, str] = {}
    for name, entry in sorted(modules.items()):
        if not isinstance(entry, dict):
            errors.append(f"{GRAPH_PATH}: module '{name}' must be an object")
            continue
        extra_paths = entry.get("additional_paths", [])
        if not isinstance(extra_paths, list):
            errors.append(f"{GRAPH_PATH}: module '{name}' additional_paths must be a list")
            extra_paths = []
        for mod_path in [entry.get("path"), *extra_paths]:
            if not isinstance(mod_path, str) or not mod_path or not (repo / mod_path).is_dir():
                errors.append(f"{GRAPH_PATH}: module '{name}' path '{mod_path}' does not exist")
            elif (Path(mod_path).is_absolute() or Path(mod_path).as_posix() != mod_path
                  or (repo / mod_path).resolve() != repo.resolve() / mod_path):
                errors.append(f"{GRAPH_PATH}: use a repository-relative module path for '{mod_path}'")
            elif mod_path in path_map:
                errors.append(f"{GRAPH_PATH}: duplicate owner for '{mod_path}'")
            else:
                path_map[mod_path] = name
        deps = entry.get("allowed_dependencies")
        if not isinstance(deps, list) or not all(isinstance(d, str) for d in deps):
            errors.append(f"{GRAPH_PATH}: module '{name}' allowed_dependencies must be a list of strings")
            continue
        dev = entry.get("allowed_dev_dependencies", [])
        if not isinstance(dev, list) or not all(isinstance(d, str) for d in dev):
            errors.append(f"{GRAPH_PATH}: module '{name}' allowed_dev_dependencies must be a list of strings")
            dev = []
        with_dev[name] = deps + dev
        for dep in with_dev[name]:
            if dep not in modules:
                errors.append(f"{GRAPH_PATH}: module '{name}' references unknown dependency '{dep}'")
        allowed[name] = deps

    cycle = _find_cycle(with_dev)
    if cycle:
        errors.append(f"{GRAPH_PATH}: cycle detected: {' -> '.join(cycle)}")

    invariants = data.get("invariants", {})
    isolated = list(invariants.get("isolated_group", ()))
    isolated_set = set(isolated)
    for mod in isolated:
        forbidden = sorted(set(with_dev.get(mod, ())) & (isolated_set - {mod}))
        if forbidden:
            errors.append(
                f"{GRAPH_PATH}: invariant violated: '{mod}' may not depend on sibling(s) "
                f"{', '.join(forbidden)}"
            )

    # Check actual Cargo path dependencies against allowed_dependencies.
    workspace = repo / "Cargo.toml"
    inherited = {}
    if workspace.is_file():
        config = tomllib.loads(workspace.read_text(encoding="utf-8"))["workspace"]
        inherited = {
            name: repo / spec["path"]
            for name, spec in config.get("dependencies", {}).items()
            if isinstance(spec, dict) and "path" in spec
        }
        for member in config["members"]:
            if member not in path_map:
                errors.append(f"{GRAPH_PATH}: workspace member '{member}' has no owner")
    for directory, owner in path_map.items():
        manifest_rel = f"{directory}/Cargo.toml"
        manifest = repo / manifest_rel
        if not manifest.is_file():
            continue
        parsed = tomllib.loads(manifest.read_text(encoding="utf-8"))
        for section, dep_path in _cargo_path_deps(parsed, manifest.parent, inherited):
            target = _module_for_path(repo, dep_path, path_map)
            if target is None or target == owner:
                continue
            permitted = with_dev if section == "dev-dependencies" else allowed
            if target not in permitted.get(owner, ()):
                errors.append(
                    f"{manifest_rel}: undeclared or forbidden dependency {owner} -> {target} "
                    f"(via path '{dep_path.resolve().relative_to(repo.resolve())}')"
                )

    # Check relative cross-module imports in the contract tests.
    for owner, dir_rel, patterns in _SCRIPT_SCANS:
        scan_dir = repo / dir_rel
        if not scan_dir.is_dir():
            continue
        for pattern in patterns:
            for file in sorted(scan_dir.glob(pattern)):
                text = file.read_text(encoding="utf-8")
                rel_file = file.relative_to(repo).as_posix()
                for match in _IMPORT_RE.finditer(text):
                    spec = match.group(1) or match.group(2)
                    target = _module_for_path(repo, file.parent / spec, path_map)
                    if target is None or target == owner:
                        continue
                    if target not in allowed.get(owner, ()):
                        errors.append(
                            f"{rel_file}: undeclared or forbidden import {owner} -> {target} "
                            f"(via '{spec}')"
                        )

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    args = parser.parse_args(argv)
    errors = check_repo(args.repo.resolve())
    for error in errors:
        print(f"::error::{error}", file=sys.stderr)
    if errors:
        return 1
    print(f"check_module_graph: {len(EXPECTED_MODULES)} modules acyclic; invariants and observed cross-module edges pass")
    return 0


if __name__ == "__main__":
    sys.exit(main())
