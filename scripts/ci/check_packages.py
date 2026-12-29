#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Check that every published package is ready for crates.io.

    python3 scripts/ci/check_packages.py            # check the workspace
    python3 scripts/ci/check_packages.py --order    # print the packages in the order to publish them
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from graphlib import TopologicalSorter
from pathlib import Path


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
        if bool(package["license"]) == bool(package["license_file"]):
            errors.append(f"{name}: set either license or license-file")
        # The MIT terms ask for the notice in every copy, and an archive holds only its own folder.
        licence = folder / "LICENSE"
        if not licence.is_file():
            errors.append(f"{name}: link LICENSE to the licence at the root")
        elif package["license"] == "MIT" and licence.read_bytes() != (root / "LICENSE").read_bytes():
            errors.append(f"{name}: LICENSE differs from the MIT licence at the root")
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


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--order", action="store_true", help="print the packages in the order to publish them")
    args = parser.parse_args()
    packages = workspace(args.root)
    errors = check(args.root, packages)
    for error in errors:
        print(error, file=sys.stderr)
    if args.order and not errors:
        print("\n".join(order(packages)))
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
