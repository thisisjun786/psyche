"""Exercise the public naming checks on tracked files in a small workspace."""

import subprocess
from pathlib import Path

import pytest

from scripts.ci import check_old_names, check_psyche_alone

TERMS = "Icarus Pieria Moirai Cradle Mnemosyne Larnax RIYA Core Slot Outlet Plug"
MODULES = "docs/development/modules.md"
HEADER = "| Package | Folder | Purpose |\n| --- | --- | --- |"
ROW = "| `psyche-runtime` | [`crates/runtime/`](../../crates/runtime/README.md) | Host |"


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    for name, text in {
        "Cargo.toml": '[workspace]\nmembers = ["crates/runtime"]',
        "crates/runtime/Cargo.toml": '[package]\nname = "psyche-runtime"',
        **{path: TERMS for path in check_old_names.GUIDES},
        MODULES: f"{TERMS}\n{HEADER}\n{ROW}",
        "docs/licenses.md": "| Hermes Agent | origin | LINA began as a fork |",
        "docs/decisions/0035-example.md": "LINA",
        "core/README.md": "LINA",
        check_psyche_alone.CROSSINGS: "",
    }.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    subprocess.run(["git", "add", "."], cwd=tmp_path, check=True)
    return tmp_path


def test_history_and_product_boundary_link_are_allowed(repo):
    (repo / "README.md").write_text(TERMS + "\n[Boundary](docs/decisions/0035-lina-is-built-on-psyche.md)")
    assert not check_old_names.check(repo)
    assert check_psyche_alone.check(repo, None, False) == 0


@pytest.mark.parametrize(("path", "name"), [
    ("README.md", "LINA's work"),
    ("crates/runtime/README.md", "lina-server"),
    ("apps/psyche-core/src/cli.rs", "LINA_HOME"),
    ("crates/runtime/Cargo.toml", 'name = "lina-runtime"'),
    ("docs/licenses.md", "Run lina-core"),
    (MODULES, "X-Lina-Token"),
])
def test_a_product_name_cannot_return_to_a_public_surface(repo, capsys, path, name):
    with (repo / path).open("a") as output:
        output.write(f"\n{name}\n")
    assert check_psyche_alone.check(repo, None, False) == 1
    assert path in capsys.readouterr().out


@pytest.mark.parametrize(("path", "text"), [
    ("README.md", TERMS.replace("Core Slot", "core slot")),
    ("model-gateway/README.md", "# RIYA or Riya"),
    ("apps/psyche-core/src/cli.rs", TERMS.replace("Icarus", "Runtime")),
    ("crates/runtime/README.md", "Icarus uses agent-engine and toolbox"),
    (MODULES, f"{TERMS.replace('Outlet', 'Socket')}\n{HEADER}\n{ROW}"),
    (MODULES, TERMS),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n{ROW}"),
    (MODULES, f"{TERMS}\n{HEADER}\n{ROW}\n| psyche-runtime | crates/wrong/ | Duplicate |"),
    (MODULES, f"{TERMS}\n{HEADER}\n" + ROW.replace("psyche-runtime", "psyche-other")),
    (MODULES, f"{TERMS}\n{HEADER}\n" + ROW.replace("../../crates/runtime/", "../../crates/model/")),
])
def test_unofficial_terms_and_inaccurate_package_tables_fail(repo, path, text):
    (repo / path).write_text(text)
    assert any(path in error for error in check_old_names.check(repo))


def test_removing_the_module_map_cannot_bypass_the_workspace_check(repo):
    (repo / MODULES).unlink()
    assert any(MODULES in error for error in check_old_names.check(repo))
