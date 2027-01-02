# SPDX-License-Identifier: AGPL-3.0-only
"""Exercise the layer check against Cargo's own description of small workspaces."""

import copy
import json
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

from scripts.ci import check_icarus_layers

ROOT = Path(__file__).resolve().parents[2]


def package(folder: str) -> str:
    """Two packages are not named after their folder."""
    return {"record": "psys-session-journal", "seat-pg": "psys-ledger-pg"}.get(folder, f"psys-{folder}")


def crate(directory: Path, name: str, dependencies: str = "") -> None:
    (directory / "src").mkdir(parents=True)
    (directory / "src/lib.rs").touch()
    (directory / "Cargo.toml").write_text(
        f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
        f"[dependencies]\n{dependencies}\n",
        encoding="utf-8",
    )


@pytest.fixture
def workspace(tmp_path: Path) -> Path:
    root = tmp_path / "workspace"
    root.mkdir()
    (root / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["crates/*"]\nresolver = "2"\n'
        '[workspace.dependencies]\npsys-types = { path = "crates/types" }\n',
        encoding="utf-8",
    )
    types = "psys-types.workspace = true\n"
    outlets = types + 'psys-outlets = { path = "../outlets" }\n'
    for name, deps in {
        "types": "",
        "loop": 'items = { package = "psys-types", path = "../types" }',
        "outlets": types,
        "permission": types,
        "model": outlets + 'external-library = "1"',
        "record": outlets + 'psys-permission = { path = "../permission" }\n',
        "masking": "",
    }.items():
        crate(root / "crates" / name, package(name), deps)
    (root / "contracts").mkdir()
    shutil.copy(ROOT / check_icarus_layers.GRAPH, root / check_icarus_layers.GRAPH)
    return root


def allow(root: Path, owner: str, target: str) -> None:
    path = root / check_icarus_layers.GRAPH
    graph = json.loads(path.read_text(encoding="utf-8"))
    for module in graph["modules"].values():
        if owner in module["crates"]:
            module["crates"][owner]["uses"].append(target)
    path.write_text(json.dumps(graph), encoding="utf-8")


def add(root: Path, name: str, declaration: str) -> None:
    with (root / "crates" / name / "Cargo.toml").open("a", encoding="utf-8") as manifest:
        manifest.write(declaration + "\n")


def test_allowed_edges_and_external_library(workspace: Path) -> None:
    assert check_icarus_layers.check_repo(workspace) == []


def test_seat_pg_can_use_types_and_outlets(workspace: Path) -> None:
    crate(workspace / "crates/seat-pg", "psys-ledger-pg",
          'psys-types.workspace = true\npsys-outlets = { path = "../outlets" }')
    assert check_icarus_layers.check_repo(workspace) == []


def test_core_can_read_a_contract_without_a_reverse_dependency(workspace: Path) -> None:
    manifest = workspace / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace('["crates/*"]', '["crates/*", "apps/*"]'))
    crate(workspace / "crates/contract", "psys-contract")
    crate(workspace / "apps/psyche-core", "psys",
          'psys-contract = { path = "../../crates/contract" }')
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, "contract", '[dev-dependencies]\npsys = { path = "../../apps/psyche-core" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psys-contract -> psys" in error for error in errors)


def test_only_core_tests_can_use_the_mock_gateway(workspace: Path) -> None:
    manifest = workspace / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace('["crates/*"]', '["crates/*", "apps/*"]'))
    crate(workspace / "crates/mock-gateway", "psys-mock-gateway")
    crate(workspace / "crates/method", "psys-method")
    dep = 'psys-mock-gateway = { path = "../../crates/mock-gateway" }'
    app = workspace / "apps/psyche-core"
    crate(app, "psys",
          'psys-method = { path = "../../crates/method" }\n[dev-dependencies]\n' + dep)
    assert check_icarus_layers.check_repo(workspace) == []
    path = app / "Cargo.toml"
    path.write_text(path.read_text().replace("[dev-dependencies]", ""))
    assert any("psys -> psys-mock-gateway (normal)" in error
               for error in check_icarus_layers.check_repo(workspace))


def test_core_can_select_the_postgres_seat(workspace: Path) -> None:
    crate(workspace / "crates/seat-pg", "psys-ledger-pg")
    crate(workspace / "apps/psyche-core", "psys", 'psys-ledger-pg = { path = "../../crates/seat-pg" }')
    assert check_icarus_layers.check_repo(workspace) == []


def test_the_ledger_meets_the_backend_parts_only_in_its_tests(workspace: Path) -> None:
    crate(workspace / "crates/backend", "psys-backend")
    dep = 'psys-backend = { path = "../backend" }'
    crate(workspace / "crates/seat-pg", "psys-ledger-pg", "[dev-dependencies]\n" + dep)
    assert check_icarus_layers.check_repo(workspace) == []
    manifest = workspace / "crates/seat-pg/Cargo.toml"
    manifest.write_text(manifest.read_text().replace("[dev-dependencies]", ""))
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psys-ledger-pg -> psys-backend (normal)" in error for error in errors)


@pytest.mark.parametrize("owner,peer", [
    ("runtime", "seat-pg"),
    ("model", "seat-pg"),
    ("seat-pg", "runtime"),
    ("seat-pg", "model"),
    ("seat-pg", "record"),
])
def test_forbidden_seat_pg_edges(workspace: Path, owner: str, peer: str) -> None:
    crate(workspace / "crates/runtime", "psys-runtime")
    crate(workspace / "crates/seat-pg", "psys-ledger-pg")
    add(workspace, owner, f'other = {{ package = "{package(peer)}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"{package(owner)} -> {package(peer)} as other" in error for error in errors)


def test_the_recall_store_can_use_outlets_and_cognition_only(workspace: Path) -> None:
    crate(workspace / "crates/runtime", "psys-runtime")
    crate(workspace / "crates/cognition", "psys-cognition")
    crate(workspace / "crates/recall-pg", "psys-recall-pg",
          'psys-outlets = { path = "../outlets" }\npsys-cognition = { path = "../cognition" }')
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, "recall-pg", 'other = { package = "psys-runtime", path = "../runtime" }')
    assert any("psys-recall-pg -> psys-runtime as other" in error
               for error in check_icarus_layers.check_repo(workspace))


@pytest.mark.parametrize("folder", ["core", "apps/psyche-core", "apps/psyche-core/controller"])
@pytest.mark.parametrize("section, kind", [
    ("", "normal"),
    ("[dev-dependencies]", "dev"),
    ("[build-dependencies]", "build"),
    ("[target.'cfg(windows)'.dependencies]", "normal"),
])
def test_every_engine_must_build_without_the_core(workspace: Path, folder: str, section: str, kind: str) -> None:
    if folder == "apps/psyche-core/controller":
        crate(workspace / "apps/psyche-core", "showroom")
    crate(workspace / folder, "example-agent")
    crate(workspace / "crates/storage", "storage",
          f'{section}\napp = {{ package = "example-agent", path = "../../{folder}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"storage -> example-agent ({kind})" in error and folder in error for error in errors)


def test_an_independent_workspace_cannot_import_the_core(workspace: Path) -> None:
    crate(workspace / "core", "example-agent")
    crate(workspace / "tests/replay", "replay",
          '[dev-dependencies]\nexample-agent = { path = "../../core" }\n[workspace]')
    assert any("replay -> example-agent (dev)" in error for error in check_icarus_layers.check_repo(workspace))


def test_the_showroom_can_assemble_engines_and_core_parts(workspace: Path) -> None:
    crate(workspace / "core", "original-core")
    crate(workspace / "apps/psyche-core", "psys",
          'psys-model = { path = "../../crates/model" }\npsys-session-journal = { path = "../../crates/record" }')
    assert check_icarus_layers.check_repo(workspace) == []


@pytest.mark.parametrize("owner", ["model", "masking", "tools"])
@pytest.mark.parametrize("section", ["dependencies", "dev-dependencies", "build-dependencies"])
def test_no_workspace_member_can_import_the_application(
    workspace: Path, owner: str, section: str,
) -> None:
    crate(workspace / "apps/psyche-core", "psys", 'psys-types.workspace = true')
    crate(workspace / "crates/tools", "psys-tools")
    assert check_icarus_layers.check_repo(workspace) == []
    header = "" if section == "dependencies" else f"[{section}]\n"
    add(workspace, owner, header + 'app = { package = "psys", path = "../../apps/psyche-core" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"{package(owner)} -> psys as app" in error for error in errors)


@pytest.mark.parametrize("owner", ["types", "loop"])
def test_no_external_dependencies_in_pure_crates(workspace: Path, owner: str) -> None:
    add(workspace, owner, 'external-library = "1"')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"{package(owner)} -> external-library" in error for error in errors)


@pytest.mark.parametrize("section", [
    "dev-dependencies",
    "build-dependencies",
    "target.'cfg(windows)'.dependencies",
])
def test_renamed_forbidden_dependency(workspace: Path, section: str) -> None:
    add(workspace, "model", f'[{section}]\ngate = {{ package = "psys-permission", path = "../permission" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psys-model -> psys-permission as gate" in error for error in errors)


@pytest.mark.parametrize("name", ["unrelated", "psys-types"])
def test_path_outside_workspace_even_with_allowed_name(workspace: Path, name: str) -> None:
    crate(workspace.parent / "outside", name)
    add(workspace, "outlets", f'other = {{ package = "{name}", path = "../../../outside", optional = true }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psys-outlets -> {name} as other" in error for error in errors)


def test_dev_cycle_through_masking(workspace: Path) -> None:
    allow(workspace, "psys-session-journal", "psys-masking")
    add(workspace, "record", 'psys-masking = { path = "../masking" }')
    add(workspace, "masking", '[dev-dependencies]\npsys-session-journal = { path = "../record" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("cycle" in e and "psys-session-journal" in e and "psys-masking" in e for e in errors)


def test_cli_requires_every_layer(workspace: Path) -> None:
    (workspace / "crates/loop").rename(workspace / "removed")
    result = subprocess.run(
        [sys.executable, check_icarus_layers.__file__, "--root", workspace],
        capture_output=True, text=True,
    )
    assert result.returncode == 1
    assert "Add psys-loop" in result.stderr


def test_core_can_bind_a_recovery_ledger_without_an_engine_importing_the_app(workspace: Path) -> None:
    manifest = workspace / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace('["crates/*"]', '["crates/*", "apps/*"]'))
    crate(workspace / "crates/storage", "psys-storage")
    crate(workspace / "apps/psyche-core", "psys",
          'psys-storage = { path = "../../crates/storage" }')
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, "storage", '[dev-dependencies]\npsys = { path = "../../apps/psyche-core" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psys-storage -> psys" in error for error in errors)


def test_every_workspace_crate_is_listed_exactly_once() -> None:
    members = sorted(package["name"] for package in check_icarus_layers.packages(ROOT))
    graph = json.loads((ROOT / check_icarus_layers.GRAPH).read_text(encoding="utf-8"))
    assert members == sorted(name for module in graph["modules"].values() for name in module["crates"])
    assert check_icarus_layers.check_repo(ROOT) == []


def test_a_listed_crate_names_its_own_folder(workspace: Path) -> None:
    crate(workspace / "crates/elsewhere", "psys-world")
    assert check_icarus_layers.check_repo(workspace) == [
        "psys-world: write its folder crates/elsewhere in contracts/module-graph.json."]


def test_an_unlisted_crate_fails_even_without_dependencies(workspace: Path) -> None:
    crate(workspace / "crates/newcomer", "psys-newcomer")
    errors = check_icarus_layers.check_repo(workspace)
    assert len(errors) == 1
    assert "psys-newcomer: list this crate in contracts/module-graph.json" in errors[0]


SEPARATE = ["behavior", "cognition", "world", "model", "embed", "storage", "method", "runtime", "harness"]
# The modules that came later. Each meets one peer of every other module below.
LATER = ["capture", "surface", "channel", "ingest", "fleet", "git-sync", "corpus", "tools"]


@pytest.mark.parametrize("owner,peer", [
    *((a, b) for a in SEPARATE for b in SEPARATE if a != b),
    *((a, LATER[(i + 1) % len(LATER)]) for i, a in enumerate(LATER)),
    *((a, "storage") for a in LATER), *(("runtime", b) for b in LATER), *(("cognition", b) for b in LATER),
])
def test_engines_and_the_runtime_never_depend_on_one_another(workspace: Path, owner: str, peer: str) -> None:
    for name in {owner, peer} - {"model"}:
        crate(workspace / "crates" / name, package(name))
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, owner, f'[dev-dependencies]\nother = {{ package = "{package(peer)}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"{package(owner)} -> {package(peer)} as other (dev)" in error for error in errors)


def test_the_list_itself_cannot_join_two_engines(workspace: Path) -> None:
    allow(workspace, "psys-runtime", "psys-model")
    errors = check_icarus_layers.check_repo(workspace)
    assert errors == ["psys-runtime -> psys-model: remove this edge from contracts/module-graph.json. "
                      "Only an application may join the two."]


LISTS = json.loads((ROOT / check_icarus_layers.GRAPH).read_text(encoding="utf-8"))
RULES = LISTS["invariants"]
LAYERS = {name: module for module, crates in RULES["separate_modules"].items() for name in crates}


def judged(*edges: tuple[str, str], where: str = "uses") -> list[str]:
    """What the check says of the real list with these edges added."""
    graph = copy.deepcopy(LISTS)
    listed = check_icarus_layers.listed_crates(graph)
    for owner, peer in edges:
        listed[owner].setdefault(where, []).append(peer)
    return check_icarus_layers.check_list(graph)


@pytest.mark.parametrize("where", ["uses", "tests_use"])
def test_no_exception_can_join_any_two_modules(where: str) -> None:
    assert judged() == []
    for owner, module in LAYERS.items():
        for peer, other in LAYERS.items():
            if module != other and module not in RULES["shared_crates"].get(peer, ()):
                errors = judged((owner, peer), where=where)
                assert any(error.startswith(f"{owner} -> {peer}: remove this edge") for error in errors), (owner, peer)


def test_all_twelve_modules_are_held_apart() -> None:
    named = {"Icarus", "Daedalus", "Clotho", "Lachesis", "Atropos", "Mnemosyne", "Themis", "Rhea",
             "Theia", "Phoebe", "Tethys"}
    # The twelfth is the Core Slot, whose contracts everyone uses.
    assert named <= set(RULES["separate_modules"]) and RULES["core_slot"]
    placed = [*LAYERS, *RULES["adapters"], *RULES["core_slot"], *RULES["applications"]]
    assert sorted(placed) == sorted(check_icarus_layers.listed_crates(LISTS))


def test_a_listed_crate_without_a_place_fails() -> None:
    graph = copy.deepcopy(LISTS)
    graph["modules"]["core"]["crates"]["psys-newcomer"] = {"path": "crates/newcomer", "uses": []}
    error, = check_icarus_layers.check_list(graph)
    assert error.startswith("psys-newcomer: give this crate one place")


@pytest.mark.parametrize("where", ["uses", "tests_use"])
@pytest.mark.parametrize("owner,peer", [
    ("psys-permission", "psys-runtime"), ("psys-permission", "psys-session-journal"), ("psys-permission", "psys-kit"),
    ("psys-runtime", "psys-kit"), ("psys-tools", "psys-kit"), ("psys-loop", "psys-kit"),
    ("psys-outlets", "psys-permission"), ("psys-types", "psys-runtime"), ("psys-contract", "psys-kit"),
])
def test_the_kernel_is_used_one_way(where: str, owner: str, peer: str) -> None:
    assert any(f"{owner} -> {peer}" in error and "one way" in error for error in judged((owner, peer), where=where))


@pytest.mark.parametrize("owner,peer", [("permission", "runtime"), ("runtime", "kit"), ("permission", "kit")])
def test_a_manifest_cannot_turn_the_kernel_around(workspace: Path, owner: str, peer: str) -> None:
    for name in {"runtime", "kit"}:
        crate(workspace / "crates" / name, package(name))
    add(workspace, owner, f'[dev-dependencies]\n{package(peer)} = {{ path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"{package(owner)} -> {package(peer)} (dev)" in error for error in errors)


def test_an_adapter_joins_only_its_own_module_to_storage() -> None:
    assert judged(("psys-recall-pg", "psys-fleet"), ("psys-capture", "psys-capture-pg")) == [
        "psys-capture -> psys-capture-pg: remove this edge from contracts/module-graph.json. "
        "A module knows no adapter and no application.",
        "psys-recall-pg -> psys-fleet: remove this edge from contracts/module-graph.json. "
        "An adapter joins one module to storage."]


@pytest.mark.parametrize("owner,peer", [("kit", "tools"), ("backend", "channel")])
def test_the_core_slot_takes_a_module_only_as_an_option(workspace: Path, owner: str, peer: str) -> None:
    crate(workspace / "crates" / peer, package(peer))
    crate(workspace / "crates" / owner, package(owner), f'{package(peer)} = {{ path = "../{peer}", optional = true }}')
    assert check_icarus_layers.check_repo(workspace) == []
    manifest = workspace / "crates" / owner / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace(", optional = true", ""))
    error, = check_icarus_layers.check_repo(workspace)
    assert error == f"{package(owner)} -> {package(peer)}: make it optional. A core can leave this part out."


ENGINES = [name for name in SEPARATE if name not in ("runtime", "harness")]


@pytest.fixture
def assembly(workspace: Path) -> Path:
    crate(workspace / "crates/runtime", "psys-runtime")
    crate(workspace / "crates/kit", "psys-kit", 'psys-runtime = { path = "../runtime" }')
    crate(workspace / "crates/second-core", "psys-second-core",
          'psys-runtime = { path = "../runtime" }\npsys-kit = { path = "../kit" }')
    return workspace


def test_a_second_core_joins_the_runtime_the_harness_and_the_kit(assembly: Path) -> None:
    crate(assembly / "crates/harness", "psys-harness")
    add(assembly, "second-core", '[dev-dependencies]\npsys-harness = { path = "../harness" }')
    assert check_icarus_layers.check_repo(assembly) == []


@pytest.mark.parametrize("peer", ENGINES)
@pytest.mark.parametrize("owner", ["kit", "second-core"])
def test_the_kit_and_the_second_core_bring_no_engine(assembly: Path, owner: str, peer: str) -> None:
    if peer != "model":
        crate(assembly / "crates" / peer, package(peer))
    add(assembly, owner, f'other = {{ package = "{package(peer)}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(assembly)
    assert any(f"{package(owner)} -> {package(peer)} as other (normal)" in error for error in errors)


def test_only_kit_tests_may_drive_a_real_world(assembly: Path) -> None:
    crate(assembly / "crates/world", "psys-world")
    dep = '[dev-dependencies]\npsys-world = { path = "../world" }'
    add(assembly, "kit", dep)
    assert check_icarus_layers.check_repo(assembly) == []
    add(assembly, "second-core", dep)
    errors = check_icarus_layers.check_repo(assembly)
    assert len(errors) == 1 and "psys-second-core -> psys-world (dev)" in errors[0]


def test_only_second_core_tests_may_use_a_store(assembly: Path) -> None:
    crate(assembly / "crates/storage", "psys-storage")
    add(assembly, "second-core", '[dev-dependencies]\npsys-storage = { path = "../storage" }')
    assert check_icarus_layers.check_repo(assembly) == []
    add(assembly, "kit", '[dev-dependencies]\npsys-storage = { path = "../storage" }')
    errors = check_icarus_layers.check_repo(assembly)
    assert len(errors) == 1 and "psys-kit -> psys-storage (dev)" in errors[0]


@pytest.mark.parametrize("owner", ["model", "world", "runtime"])
def test_no_engine_or_runtime_depends_on_the_kit(assembly: Path, owner: str) -> None:
    if owner == "world":
        crate(assembly / "crates/world", "psys-world")
    # Cargo itself refuses a normal cycle, so the runtime could only try this in tests.
    add(assembly, owner, '[dev-dependencies]\npsys-kit = { path = "../kit" }')
    errors = check_icarus_layers.check_repo(assembly)
    assert any(f"{package(owner)} -> psys-kit (dev)" in error for error in errors)


@pytest.mark.parametrize("owner", ["psys-kit", "psys-second-core"])
def test_the_list_itself_cannot_give_the_kit_an_engine(workspace: Path, owner: str) -> None:
    allow(workspace, owner, "psys-world")
    assert check_icarus_layers.check_repo(workspace) == [
        f"{owner} -> psys-world: remove this edge from contracts/module-graph.json. A product brings its own engines."]


@pytest.mark.parametrize("name", ["masking", "contract", "storage", "mock-gateway"])
def test_self_contained_crates_use_no_other_workspace_crate(workspace: Path, name: str) -> None:
    if name != "masking":
        crate(workspace / "crates" / name, package(name))
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, name, "psys-types.workspace = true")
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"{package(name)} -> psys-types" in error for error in errors)


def test_methods_use_the_contracts_and_nothing_else(workspace: Path) -> None:
    crate(workspace / "crates/method", "psys-method")
    add(workspace, "method", "psys-types.workspace = true")
    add(workspace, "method", 'psys-outlets = { path = "../outlets" }')
    assert check_icarus_layers.check_repo(workspace) == []
    crate(workspace / "crates/harness", "psys-harness")
    add(workspace, "method", 'psys-harness = { path = "../harness" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psys-method -> psys-harness" in error for error in errors)
    assert not any("psys-method -> psys-outlets" in error for error in errors)
