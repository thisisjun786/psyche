#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Check that every published package is ready for crates.io, and that something runs every library.

    python3 scripts/ci/check_packages.py            # check the workspace
    python3 scripts/ci/check_packages.py --order    # print the packages in the order to publish them
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tomllib
from graphlib import TopologicalSorter
from pathlib import Path

LICENCE = "AGPL-3.0-only"
LIBRARY = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
# What people or CI run. A library that none of them builds in is not wired to anything.
ROOTS = {"psyche-system", "psys", "psys-second-core"}
# Libraries on main that no root uses, each with the reason. Wire a new library instead of adding it here.
UNUSED = {
    # It passes text through unchanged since automatic masking is off (0010). A rule the owner brings back goes there.
    "psys-masking",
    # Only tests talk to it.
    "psys-mock-gateway",
}


def workspace(root: Path) -> list[dict]:
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
        cwd=root, capture_output=True, text=True, check=True,
    )
    return json.loads(result.stdout)["packages"]


def published(packages: list[dict]) -> dict[str, dict]:
    # Cargo writes `publish = false` as an empty list of registries.
    return {package["name"]: package for package in packages if package["publish"] != []}


def order(packages: list[dict]) -> list[str]:
    """Each package after the ones it needs. Cargo drops a development dependency that names only a path."""
    public = published(packages)
    graph = TopologicalSorter({
        name: sorted(dep["name"] for dep in package["dependencies"] if dep.get("path") and dep["kind"] != "dev")
        for name, package in sorted(public.items())
    })
    return list(graph.static_order())


def check(root: Path, packages: list[dict]) -> list[str]:
    errors = []
    public = published(packages)
    versions = {package["version"] for package in packages}
    if len(versions) > 1:
        errors.append(f"use one version for the whole workspace, not {', '.join(sorted(versions))}")
    for name, package in sorted(public.items()):
        folder = Path(package["manifest_path"]).parent
        for field in ("description", "repository", "homepage", "readme", "keywords", "categories"):
            if not package[field]:
                errors.append(f"{name}: add {field}")
        if package["readme"] and not (folder / package["readme"]).is_file():
            errors.append(f"{name}: the readme {package['readme']} does not exist")
        # crates.io refuses more than five of each and longer keywords.
        errors += [f"{name}: use at most five {field}" for field in ("keywords", "categories") if len(package[field]) > 5]
        errors += [f"{name}: shorten the keyword {word!r} to 20 characters" for word in package["keywords"] if len(word) > 20]
        if package["license"] != LICENCE:
            errors.append(f"{name}: declare {LICENCE}, not {package['license'] or package['license_file']}")
        # The AGPL asks for its text in every copy, and an archive holds only its own folder.
        licence = folder / "LICENSE"
        if not licence.is_file():
            errors.append(f"{name}: link LICENSE to the licence at the root")
        elif licence.read_bytes() != (root / "LICENSE").read_bytes():
            errors.append(f"{name}: LICENSE differs from the licence at the root")
        for dep in package["dependencies"]:
            if not dep.get("path"):
                continue
            if dep["kind"] == "dev":
                if dep["req"] != "*":
                    errors.append(f"{name}: name only the path of the development dependency {dep['name']}")
            elif dep["name"] not in public:
                errors.append(f"{name}: depends on {dep['name']}, which is not published")
            elif dep["req"] != f"={package['version']}":
                errors.append(f"{name}: ask for {dep['name']} ={package['version']}, not {dep['req']}")
    return errors


def check_used(packages: list[dict]) -> list[str]:
    """A library needs a path of normal or build dependencies from a root. Use in tests alone does not count."""
    members = {package["name"]: package for package in packages}
    used: set[str] = set()
    pending = sorted(ROOTS & members.keys())
    while pending:
        name = pending.pop()
        if name not in used:
            used.add(name)
            pending += [dep["name"] for dep in members[name]["dependencies"]
                        if dep.get("path") and dep["kind"] != "dev" and dep["name"] in members]
    libraries = {name for name, package in members.items()
                 if any(LIBRARY & set(target["kind"]) for target in package["targets"])}
    return [
        f"{name}: no application uses this library. Call it from {', '.join(sorted(ROOTS))} or a library they use, "
        "in the same pull request"
        for name in sorted(libraries - used - UNUSED)
    ] + [f"{name}: remove it from UNUSED in scripts/ci/check_packages.py" for name in sorted(UNUSED - (libraries - used))]


def check_lists(root: Path, packages: list[dict]) -> list[str]:
    """The dependency policies refuse the AGPL, so each names the published packages that may use it."""
    deny = tomllib.loads((root / "deny.toml").read_text(encoding="utf-8"))["licenses"]
    about = tomllib.loads((root / "scripts/release/about.toml").read_text(encoding="utf-8"))
    lists = {
        "deny.toml": {entry["crate"]: entry["allow"] for entry in deny.get("exceptions", [])},
        "scripts/release/about.toml": {
            name: table["accepted"] for name, table in about.items() if isinstance(table, dict) and "accepted" in table
        },
    }
    expected = {name: [LICENCE] for name in published(packages)}
    return [
        f"{path}: accept {LICENCE} for exactly the published packages. Check {', '.join(wrong)}"
        for path, found in lists.items()
        if (wrong := sorted(name for name in expected | found if expected.get(name) != found.get(name)))
    ]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--order", action="store_true", help="print the packages in the order to publish them")
    args = parser.parse_args()
    packages = workspace(args.root)
    errors = check(args.root, packages) + check_lists(args.root, packages) + check_used(packages)
    for error in errors:
        print(error, file=sys.stderr)
    if args.order and not errors:
        print("\n".join(order(packages)))
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
