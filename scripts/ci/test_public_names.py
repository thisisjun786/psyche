"""Exercise the public naming checks on tracked files in a small workspace."""

import subprocess
from pathlib import Path

import pytest

from scripts.ci import check_old_names, check_psyche_alone

TERMS = ("Icarus Pieria Moirai Cradle Mnemosyne Themis Rhea Core Slot Outlet Plug Gaia Clotho Lachesis Atropos "
         "Daedalus Theia Phoebe Tethys 1 Kernel · 2 Engines · 12 Modules")
MODULES = "docs/development/modules.md"
HEADER = "| Package | Folder | Owner | Licence | Purpose |\n| --- | --- | --- | --- | --- |"
ROW = "| `psys-runtime` | [`crates/runtime/`](../../crates/runtime/README.md) | Icarus | AGPL-3.0-only | Host |"


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    for name, text in {
        "Cargo.toml": '[workspace]\nmembers = ["crates/runtime"]\n[workspace.package]\nlicense = "AGPL-3.0-only"',
        "crates/runtime/Cargo.toml": '[package]\nname = "psys-runtime"\nlicense.workspace = true',
        ".design-map/map.json": '{"engines":[{"id":"icarus","live_paths":["crates/runtime/"]}]}',
        **{path: TERMS for path in check_old_names.GUIDES},
        MODULES: f"{TERMS}\n{HEADER}\n{ROW}",
        "docs/licenses.md": "| `LICENSE` | Copyright (c) 2026 LINA |",
        "docs/decisions/0006-example.md": "LINA",
        check_psyche_alone.CROSSINGS: "",
    }.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    subprocess.run(["git", "add", "."], cwd=tmp_path, check=True)
    return tmp_path


def test_history_and_product_boundary_link_are_allowed(repo):
    (repo / "README.md").write_text(TERMS + "\n[Boundary](docs/decisions/0006-lina-is-built-on-psyche.md)")
    assert not check_old_names.check(repo)
    assert check_psyche_alone.check(repo, None, False) == 0


@pytest.mark.parametrize(("path", "name"), [
    ("README.md", "LINA's work"),
    ("crates/runtime/README.md", "lina-server"),
    ("apps/psyche-core/src/cli.rs", "LINA_HOME"),
    ("crates/runtime/Cargo.toml", 'name = "lina-runtime"'),
    ("docs/licenses.md", "Run lina-core"),
    (MODULES, "X-Lina-Token"),
    ("crates/runtime/src/host.rs", "let linaHome = 1;"),
    ("tests/ci/fixture.yml", "lina_core"),
    ("contracts/host/a.ts", "getLinaCore()"),
])
def test_a_product_name_cannot_return_to_a_public_surface(repo, capsys, path, name):
    (repo / path).parent.mkdir(parents=True, exist_ok=True)
    with (repo / path).open("a") as output:
        output.write(f"\n{name}\n")
    subprocess.run(["git", "add", "."], cwd=repo, check=True)
    assert check_psyche_alone.check(repo, None, False) == 1
    assert path in capsys.readouterr().out


@pytest.mark.parametrize(("path", "text"), [
    ("README.md", TERMS.replace("Core Slot", "core slot")),
    ("README.md", TERMS.replace("Gaia", "Foundation")),
    ("README.md", TERMS.replace("Themis", "Larnax")),
    ("README.md", TERMS.replace("12 Modules", "7 Modules")),
    (MODULES, f"{TERMS.replace('Tethys', 'Messages')}\n{HEADER}\n{ROW}"),
    (MODULES, f"{TERMS.replace('Clotho', 'World')}\n{HEADER}\n{ROW}"),
    ("crates/behavior/README.md", "Pieria Outlet Plug"),
    ("model-gateway/README.md", "# RIYA or Riya"),
    ("apps/psyche-core/src/cli.rs", TERMS.replace("Icarus", "Runtime")),
    ("apps/psyche-core/src/cli.rs", TERMS.replace("Lachesis", "Behavior")),
    ("crates/runtime/README.md", "Icarus uses agent-engine and toolbox"),
    (MODULES, f"{TERMS.replace('Outlet', 'Socket')}\n{HEADER}\n{ROW}"),
    (MODULES, TERMS),
    (MODULES, f"{TERMS}\n{HEADER}\n|{ROW}"),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n| psys-runtime |"),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n| --- | bogus |"),
    (MODULES, f"{TERMS}\n{HEADER} | --- |\n{ROW}"),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n\n| Package | Folder | Purpose |\n| --- | --- | --- |\n{ROW}"),
    (MODULES, f"{TERMS}\n{HEADER}\n" + ROW.replace("Icarus", "Rhea")),
    (MODULES, f"{TERMS}\n{HEADER}\n" + ROW.replace("AGPL-3.0-only", "MIT")),
    ("crates/model/README.md", "The model Outlet"),
    ("crates/runtime/README.md", "Icarus calls riya"),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n{ROW}"),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n| psys-runtime | crates/wrong/ | Duplicate |"),
    (MODULES, f"{TERMS}\n{HEADER}\n" + ROW.replace("psys-runtime", "psyche-other")),
    (MODULES, f"{TERMS}\n{HEADER}\n" + ROW.replace("../../crates/runtime/", "../../crates/model/")),
])
def test_unofficial_terms_and_inaccurate_package_tables_fail(repo, path, text):
    (repo / path).write_text(text)
    assert any(path in error for error in check_old_names.check(repo))


def test_a_guide_can_name_the_module_that_exports_the_gateway(repo):
    (repo / "crates/runtime/README.md").write_text("Icarus calls Rhea through the module `riya`")
    assert not check_old_names.check(repo)


@pytest.mark.parametrize("text", ["Set PSYCHE_GATEWAY=RIYA and RIYA_ACCOUNT", "Workers call /riya/v1/answers"])
def test_settings_and_addresses_keep_the_old_gateway_name(repo, text):
    (repo / "model-gateway/README.md").write_text(f"Rhea. {text}")
    assert not check_old_names.check(repo)


def test_the_module_map_names_the_owner_and_not_the_card_id(repo):
    (repo / ".design-map/map.json").write_text('{"engines":[{"id":"larnax","live_paths":["crates/runtime/"]}]}')
    assert any("Themis" in error for error in check_old_names.check(repo))
    (repo / MODULES).write_text(f"{TERMS}\n{HEADER}\n" + ROW.replace("Icarus", "Themis"))
    assert not check_old_names.check(repo)


def test_removing_the_module_map_cannot_bypass_the_workspace_check(repo):
    (repo / MODULES).unlink()
    assert any(MODULES in error for error in check_old_names.check(repo))


def test_a_matching_table_cannot_relicense_a_package(repo):
    (repo / "crates/runtime/Cargo.toml").write_text('[package]\nname = "psys-runtime"\nlicense = "Apache-2.0"')
    (repo / MODULES).write_text(f"{TERMS}\n{HEADER}\n" + ROW.replace("AGPL-3.0-only", "Apache-2.0"))
    assert any("crates/runtime" in error for error in check_old_names.check(repo))


def test_shared_ownership_includes_nested_engine_paths_once(repo):
    (repo / ".design-map/map.json").write_text(
        '{"engines":[{"id":"icarus","live_paths":["crates/runtime/"]},'
        '{"id":"riya","live_paths":["crates/runtime/src/a/","crates/runtime/src/b/"]}]}'
    )
    assert any(MODULES in error for error in check_old_names.check(repo))
    (repo / MODULES).write_text(f"{TERMS}\n{HEADER}\n" + ROW.replace("Icarus", "Icarus, Rhea"))
    assert not check_old_names.check(repo)


@pytest.mark.parametrize(("declared", "passes"), [
    ("license.workspace = true", True),
    ('license-file = "LICENSE"', False),
    ('license = "MIT"', False),
])
def test_psyche_core_shares_the_project_licence(repo, declared, passes):
    app = repo / "apps/psyche-core"
    (app / "Cargo.toml").write_text(f'[package]\nname = "psys"\n{declared}')
    (repo / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["apps/psyche-core"]\n[workspace.package]\nlicense = "AGPL-3.0-only"')
    (repo / ".design-map/map.json").write_text('{"engines":[{"id":"psyche-core","live_paths":["apps/psyche-core/"]}]}')
    row = "| `psys` | [`apps/psyche-core/`](../../apps/psyche-core/README.md) | Psyche Core | AGPL-3.0-only | App |"
    (repo / MODULES).write_text(f"{TERMS}\n{HEADER}\n{row}")
    errors = check_old_names.check(repo)
    assert not errors if passes else any("apps/psyche-core" in error for error in errors)
