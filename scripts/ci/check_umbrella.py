#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Check that `psyche-system` links only the parts a core turns on.

    python3 scripts/ci/check_umbrella.py            # names of the features and what each one links
    python3 scripts/ci/check_umbrella.py --build    # also type-check the assemblies, each as Cargo resolves it alone

Without features it is the Core Slot and Icarus. Every other package waits behind the
feature of its role, and each module can be left out while the rest builds unchanged."""

import argparse
import json
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

UMBRELLA = "psyche-system"
# The Core Slot, and Icarus with its loop and journal.
BASE = {"psys-types", "psys-outlets", "psys-contract", "psys-permission", "psys-backend", "psys-kit",
        "psys-session-journal", "psys-runtime", "psys-loop"}
# The features that hold each module outside the base.
MODULES = {
    "Daedalus": {"harness"},
    "Clotho": {"world"},
    "Lachesis": {"behavior"},
    "Atropos": {"cognition"},
    "Mnemosyne": {"storage", "corpus"},
    "Themis": {"method"},
    "Rhea": {"model", "embed"},
    "Theia": {"surface", "capture"},
    "Phoebe": {"fleet-ledger"},
    "Tethys": {"channel", "ingest"},
}
# Built one by one beside the assemblies that leave a module out.
ALONE = ["tools", "pg", "fleet-ledger", "surface-browser", "pack-coding", "pack-general", "full"]
# What a core must not get with a part that does without it.
LIGHT = {"fleet-ledger": {"axum", "libsqlite3-sys", "rcgen", "reqwest", "rusqlite", "rustls"},
         "fleet-pg": {"libsqlite3-sys", "rcgen", "rusqlite"}}
# Features that stand for several others.
GROUPS = {"default", "full", "pg"}


def closure(features: dict[str, list[str]], names: set[str]) -> set[str]:
    """Every feature that these turn on, themselves included."""
    found, pending = set(), list(names)
    while pending:
        name = pending.pop()
        if name in features and name not in found:
            found.add(name)
            pending.extend(features[name])
    return found


def linked(features: dict[str, list[str]], names: set[str]) -> set[str]:
    """The packages of this repository that these features should link, and no more."""
    on = closure(features, names)
    return BASE | {item[4:] for name in on for item in features[name] if item.startswith("dep:")}


def assemblies(features: dict[str, list[str]]) -> dict[str, set[str]]:
    every = features.keys() - GROUPS
    chosen = {"nothing": set()}
    chosen |= {f"only {name}": {name} for name in ALONE}
    chosen |= {f"all but {module}": {name for name in every if not closure(features, {name}) & parts}
               for module, parts in MODULES.items()}
    return chosen


def check_names(package: dict) -> list[str]:
    features = package["features"]
    errors = []
    if features.get("default"):
        errors.append("Leave the feature default empty. A core names what it wants.")
    for dep in package["dependencies"]:
        if dep["kind"] is not None or not dep.get("path"):
            continue
        name, role = dep["name"], dep["name"].removeprefix("psys-")
        if name in BASE:
            if dep["optional"]:
                errors.append(f"{name} belongs to the smallest core. Do not make it optional.")
        elif not dep["optional"]:
            errors.append(f"{name}: make it optional behind the feature {role}.")
        elif f"dep:{name}" not in features.get(role, []):
            errors.append(f"{name}: turn it on with the feature {role}, which is its role.")
    for group, members in (("full", features.keys() - GROUPS),
                           ("pg", {name for name in features if name.endswith("-pg")})):
        for name in sorted(members - closure(features, {group})):
            errors.append(f"Add {name} to the feature {group}.")
    for module, parts in MODULES.items():
        for name in sorted(parts - features.keys()):
            errors.append(f"{module} has no feature {name}.")
    owned = set().union(*MODULES.values()) | {"tools", "git-sync", "connector-runner", "host"}
    for name in sorted(features.keys() - GROUPS):
        if not closure(features, {name}) & owned:
            errors.append(f"{name}: say in MODULES which module it belongs to.")
    return errors


def command(verb: str, names: set[str]) -> list[str]:
    return ["cargo", verb, "--locked", "-p", UMBRELLA, "--no-default-features", "--features", ",".join(sorted(names))]


def check_tree(root: Path, features: dict[str, list[str]], title: str, names: set[str]) -> list[str]:
    result = subprocess.run([*command("tree", names), "-e", "normal", "--prefix", "none", "-f", "{p}"],
                            cwd=root, capture_output=True, text=True)
    if result.returncode:
        return [f"{title}: {result.stderr.strip()}"]
    every = {line.split()[0] for line in result.stdout.splitlines() if line}
    found = {name for name in every if name.startswith("psys-")}
    wanted = linked(features, names)
    heavy = LIGHT.get(next(iter(names)), set()) & every if len(names) == 1 else set()
    return [f"{title}: {name} is linked and no feature asked for it." for name in sorted(found - wanted)] + [
        f"{title}: {name} is missing." for name in sorted(wanted - found)] + [
        f"{title}: {name} is linked, and this part does without it." for name in sorted(heavy)]


def build(root: Path, title: str, names: set[str]) -> list[str]:
    start = time.monotonic()
    result = subprocess.run([*command("check", names), "--quiet"], cwd=root, capture_output=True, text=True)
    print(f"{title}: {'builds' if result.returncode == 0 else 'fails'} ({time.monotonic() - start:.0f}s)", flush=True)
    return [f"{title}:\n{result.stderr.strip()}"] if result.returncode else []


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--build", action="store_true", help="also type-check every assembly")
    args = parser.parse_args()
    metadata = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
                              cwd=args.root, capture_output=True, text=True, check=True)
    package = next(p for p in json.loads(metadata.stdout)["packages"] if p["name"] == UMBRELLA)
    errors = check_names(package)
    if not errors:
        features = package["features"]
        chosen = assemblies(features)
        singles = {f"only {name}": {name} for name in features if name != "default"}
        with ThreadPoolExecutor(4) as pool:
            jobs = [pool.submit(check_tree, args.root, features, *item) for item in (chosen | singles).items()]
            errors = [error for job in jobs for error in job.result()]
        if args.build and not errors:
            errors = [error for item in chosen.items() for error in build(args.root, *item)]
    for error in errors:
        print(error, file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
