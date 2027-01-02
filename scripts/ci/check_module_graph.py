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

_SCRIPT_SCANS = (
    ("contracts", "contracts/host", ("*.mjs", "*.ts")),
)
_IMPORT_RE = re.compile(
    r"""(?:import|export)\s+(?:type\s+)?(?:[^"'();]*?\s+from\s+)?["'](\.[^"']+)["']"""
    r"""|import\s*\(\s*["'](\.[^"']+)["']\s*\)"""
)


def _strings(value: object) -> bool:
    return isinstance(value, list) and all(isinstance(item, str) for item in value)


def _find_cycle(graph: dict[str, set[str]]) -> list[str] | None:
    state: dict[str, int] = {}
    stack: list[str] = []

    def dfs(node: str) -> list[str] | None:
        state[node] = 1
        stack.append(node)
        for dep in sorted(graph.get(node, ())):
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
    path_map: dict[str, str] = {}
    crate_by_path: dict[str, str] = {}
    owners: dict[str, str] = {}
    crates: dict[str, dict] = {}
    for name, entry in sorted(modules.items()):
        if (not isinstance(entry, dict) or not isinstance(entry.get("crates"), dict)
                or not _strings(entry.get("paths", []))):
            errors.append(f"{GRAPH_PATH}: module '{name}' needs an object 'crates', and 'paths' must be a list of strings")
            continue
        module_paths = list(entry.get("paths", []))
        crate_paths: dict[str, str] = {}
        for crate, spec in sorted(entry["crates"].items()):
            if (not isinstance(spec, dict) or not isinstance(spec.get("path"), str)
                    or not _strings(spec.get("uses")) or not _strings(spec.get("tests_use", []))):
                errors.append(f"{GRAPH_PATH}: crate '{crate}' needs a 'path', and 'uses' and 'tests_use' must be lists of strings")
                continue
            if crate in owners:
                errors.append(f"{GRAPH_PATH}: crate '{crate}' is in both '{owners[crate]}' and '{name}'")
                continue
            owners[crate], crates[crate] = name, spec
            module_paths.append(spec["path"])
            crate_paths[spec["path"]] = crate
        for mod_path in module_paths:
            if not mod_path or not (repo / mod_path).is_dir():
                errors.append(f"{GRAPH_PATH}: module '{name}' path '{mod_path}' does not exist")
            elif (Path(mod_path).is_absolute() or Path(mod_path).as_posix() != mod_path
                  or (repo / mod_path).resolve() != repo.resolve() / mod_path):
                errors.append(f"{GRAPH_PATH}: use a repository-relative module path for '{mod_path}'")
            elif mod_path in path_map:
                errors.append(f"{GRAPH_PATH}: duplicate owner for '{mod_path}'")
            else:
                path_map[mod_path] = name
                if mod_path in crate_paths:
                    crate_by_path[mod_path] = crate_paths[mod_path]

    # A module may use another exactly where one of its crates may.
    allowed: dict[str, set[str]] = {name: set() for name in modules}
    with_dev: dict[str, set[str]] = {name: set() for name in modules}
    for crate, spec in crates.items():
        owner = owners[crate]
        for field, graphs in (("uses", (allowed, with_dev)), ("tests_use", (with_dev,))):
            for target in spec.get(field, []):
                if target not in owners:
                    errors.append(f"{GRAPH_PATH}: crate '{crate}' references unknown crate '{target}'")
                elif owners[target] != owner:
                    for graph in graphs:
                        graph[owner].add(owners[target])

    cycle = _find_cycle(with_dev)
    if cycle:
        errors.append(f"{GRAPH_PATH}: cycle detected: {' -> '.join(cycle)}")

    invariants = data.get("invariants", {})
    for rule, names in invariants.items():
        known = modules if rule == "isolated_group" else owners
        named = set(names)
        if isinstance(names, dict):
            # The keys of `separate_modules` and the values of `shared_crates` are module names.
            values = {name for group in names.values() for name in group}
            named = values if rule == "separate_modules" else named if rule == "shared_crates" else named | values
        for unknown in sorted(named - known.keys()):
            errors.append(f"{GRAPH_PATH}: invariant '{rule}' names unknown '{unknown}'")
    isolated = list(invariants.get("isolated_group", ()))
    isolated_set = set(isolated)
    for mod in isolated:
        forbidden = sorted(set(with_dev.get(mod, ())) & (isolated_set - {mod}))
        if forbidden:
            errors.append(
                f"{GRAPH_PATH}: invariant violated: '{mod}' may not depend on sibling(s) "
                f"{', '.join(forbidden)}"
            )

    # Check actual Cargo path dependencies against the graph.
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
    repo_resolved = repo.resolve()
    for directory, owner in path_map.items():
        manifest_rel = f"{directory}/Cargo.toml"
        manifest = repo / manifest_rel
        if not manifest.is_file():
            continue
        parsed = tomllib.loads(manifest.read_text(encoding="utf-8"))
        actual_uses: set[str] = set()
        actual_tests_use: set[str] = set()
        for section, dep_path in _cargo_path_deps(parsed, manifest.parent, inherited):
            try:
                dep_rel = dep_path.resolve().relative_to(repo_resolved).as_posix()
            except ValueError:
                dep_rel = None
            if dep_rel is not None and (dep_crate := crate_by_path.get(dep_rel)):
                if section == "dev-dependencies":
                    actual_tests_use.add(dep_crate)
                else:
                    actual_uses.add(dep_crate)
            target = _module_for_path(repo, dep_path, path_map)
            if target is None or target == owner:
                continue
            permitted = with_dev if section == "dev-dependencies" else allowed
            if target not in permitted.get(owner, ()):
                errors.append(
                    f"{manifest_rel}: undeclared or forbidden dependency {owner} -> {target} "
                    f"(via path '{dep_path.resolve().relative_to(repo_resolved)}')"
                )
        if crate := crate_by_path.get(directory):
            spec = crates[crate]
            for target_crate in spec.get("uses", []):
                if target_crate in owners and target_crate not in actual_uses:
                    if target_crate in actual_tests_use:
                        errors.append(
                            f"{GRAPH_PATH}: crate '{crate}' declares unused 'uses' edge "
                            f"{crate} -> {target_crate} (used only in dev-dependencies of "
                            f"{manifest_rel}; move to 'tests_use')"
                        )
                    else:
                        errors.append(
                            f"{GRAPH_PATH}: crate '{crate}' declares unused 'uses' edge "
                            f"{crate} -> {target_crate} (not in {manifest_rel})"
                        )
            for target_crate in spec.get("tests_use", []):
                if target_crate in owners and target_crate not in actual_tests_use:
                    if target_crate in actual_uses:
                        errors.append(
                            f"{GRAPH_PATH}: crate '{crate}' declares redundant 'tests_use' edge "
                            f"{crate} -> {target_crate} (already used in non-dev dependencies of {manifest_rel})"
                        )
                    else:
                        errors.append(
                            f"{GRAPH_PATH}: crate '{crate}' declares unused 'tests_use' edge "
                            f"{crate} -> {target_crate} (not in dev-dependencies of {manifest_rel})"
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
    print("check_module_graph: modules acyclic; invariants and observed cross-module edges pass")
    return 0


if __name__ == "__main__":
    sys.exit(main())
