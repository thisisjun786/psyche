# SPDX-License-Identifier: AGPL-3.0-only
"""The features of psyche-system keep their names, and each one links only its own parts."""

import copy
import json
import subprocess
from pathlib import Path

import pytest

from scripts.ci import check_icarus_layers, check_umbrella

ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture(scope="module")
def manifest() -> dict:
    found = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
                           cwd=ROOT, capture_output=True, text=True, check=True)
    return next(p for p in json.loads(found.stdout)["packages"] if p["name"] == check_umbrella.UMBRELLA)


@pytest.fixture
def package(manifest: dict) -> dict:
    return copy.deepcopy(manifest)


def test_the_manifest_keeps_the_rules(package: dict) -> None:
    assert check_umbrella.check_names(package) == []


def test_every_module_outside_the_base_can_be_left_out(package: dict) -> None:
    features = package["features"]
    chosen = check_umbrella.assemblies(features)
    graph = json.loads((ROOT / check_icarus_layers.GRAPH).read_text(encoding="utf-8"))
    modules = graph["invariants"]["separate_modules"]
    assert check_umbrella.linked(features, chosen["nothing"]) == check_umbrella.BASE
    for module in check_umbrella.MODULES:
        left = check_umbrella.linked(features, chosen[f"all but {module}"])
        assert not left & set(modules[module]), module
        # Every other module is still there.
        for other in check_umbrella.MODULES.keys() - {module}:
            assert left & set(modules[other]), (module, other)


@pytest.mark.parametrize("change,error", [
    (lambda p: p["features"]["default"].append("tools"), "Leave the feature default empty"),
    (lambda p: p["features"]["full"].remove("git-sync"), "Add git-sync to the feature full."),
    (lambda p: p["features"]["pg"].remove("ingest-pg"), "Add ingest-pg to the feature pg."),
    (lambda p: p["features"].update({"daedalus": p["features"].pop("harness")}), "psys-harness: turn it on with the feature harness"),
    (lambda p: p["features"].update({"lonely": []}), "lonely: say in MODULES"),
])
def test_a_broken_rule_is_named(package: dict, change, error: str) -> None:
    change(package)
    assert any(found.startswith(error) for found in check_umbrella.check_names(package))


def test_a_required_part_outside_the_base_is_refused(package: dict) -> None:
    next(dep for dep in package["dependencies"] if dep["name"] == "psys-tools")["optional"] = False
    assert check_umbrella.check_names(package) == ["psys-tools: make it optional behind the feature tools."]


def test_an_unasked_package_in_the_tree_is_reported(package: dict, monkeypatch: pytest.MonkeyPatch) -> None:
    tree = "psyche-system v1\n" + "\n".join(f"{name} v1" for name in check_umbrella.BASE | {"psys-tools"})
    monkeypatch.setattr(check_umbrella.subprocess, "run",
                        lambda *_, **__: subprocess.CompletedProcess([], 0, tree, ""))
    assert check_umbrella.check_tree(ROOT, package["features"], "nothing", set()) == [
        "nothing: psys-tools is linked and no feature asked for it."]
