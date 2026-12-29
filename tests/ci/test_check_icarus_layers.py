# SPDX-License-Identifier: MIT
"""Exercise the layer check against Cargo's own description of small workspaces."""

import subprocess
import sys
from pathlib import Path

import pytest

from scripts.ci import check_icarus_layers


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
        '[workspace.dependencies]\npsyche-types = { path = "crates/types" }\n',
        encoding="utf-8",
    )
    types = "psyche-types.workspace = true\n"
    outlets = types + 'psyche-outlets = { path = "../outlets" }\n'
    for name, deps in {
        "types": "",
        "loop": 'items = { package = "psyche-types", path = "../types" }',
        "outlets": types,
        "permission": outlets,
        "model": outlets + 'external-library = "1"',
        "record": outlets + 'psyche-permission = { path = "../permission" }\n'
                            'psyche-masking = { path = "../masking" }',
        "masking": "",
    }.items():
        crate(root / "crates" / name, f"psyche-{name}", deps)
    return root


def add(root: Path, name: str, declaration: str) -> None:
    with (root / "crates" / name / "Cargo.toml").open("a", encoding="utf-8") as manifest:
        manifest.write(declaration + "\n")


def test_allowed_edges_and_external_library(workspace: Path) -> None:
    assert check_icarus_layers.check_repo(workspace) == []


def test_seat_pg_can_use_types_and_outlets(workspace: Path) -> None:
    crate(workspace / "crates/seat-pg", "psyche-seat-pg",
          'psyche-types.workspace = true\npsyche-outlets = { path = "../outlets" }')
    assert check_icarus_layers.check_repo(workspace) == []


def test_core_can_read_a_contract_without_a_reverse_dependency(workspace: Path) -> None:
    manifest = workspace / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace('["crates/*"]', '["crates/*", "apps/*"]'))
    crate(workspace / "crates/contract", "psyche-contract")
    crate(workspace / "apps/psyche-core", "psyche-core",
          'psyche-contract = { path = "../../crates/contract" }')
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, "contract", '[dev-dependencies]\npsyche-core = { path = "../../apps/psyche-core" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psyche-contract -> psyche-core" in error for error in errors)


def test_only_core_tests_can_use_the_mock_gateway(workspace: Path) -> None:
    manifest = workspace / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace('["crates/*"]', '["crates/*", "apps/*"]'))
    crate(workspace / "crates/mock-gateway", "psyche-mock-gateway")
    crate(workspace / "crates/method", "psyche-method")
    dep = 'psyche-mock-gateway = { path = "../../crates/mock-gateway" }'
    app = workspace / "apps/psyche-core"
    crate(app, "psyche-core",
          'psyche-method = { path = "../../crates/method" }\n[dev-dependencies]\n' + dep)
    assert check_icarus_layers.check_repo(workspace) == []
    path = app / "Cargo.toml"
    path.write_text(path.read_text().replace("[dev-dependencies]", ""))
    assert any("psyche-core -> psyche-mock-gateway (normal)" in error
               for error in check_icarus_layers.check_repo(workspace))


def test_core_can_select_the_postgres_seat(workspace: Path) -> None:
    crate(workspace / "crates/seat-pg", "psyche-seat-pg")
    crate(workspace / "apps/psyche-core", "psyche-core", 'psyche-seat-pg = { path = "../../crates/seat-pg" }')
    assert check_icarus_layers.check_repo(workspace) == []


@pytest.mark.parametrize("owner,peer", [
    ("runtime", "seat-pg"),
    ("model", "seat-pg"),
    ("seat-pg", "runtime"),
    ("seat-pg", "model"),
    ("seat-pg", "record"),
])
def test_forbidden_seat_pg_edges(workspace: Path, owner: str, peer: str) -> None:
    crate(workspace / "crates/runtime", "psyche-runtime")
    crate(workspace / "crates/seat-pg", "psyche-seat-pg")
    add(workspace, owner, f'other = {{ package = "psyche-{peer}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-{owner} -> psyche-{peer} as other" in error for error in errors)


@pytest.mark.parametrize("name", ["recall-pg", "embed"])
def test_mind_backends_can_use_outlets_and_cognition_only(workspace: Path, name: str) -> None:
    crate(workspace / "crates/runtime", "psyche-runtime")
    crate(workspace / "crates/cognition", "psyche-cognition")
    crate(workspace / f"crates/{name}", f"psyche-{name}",
          'psyche-outlets = { path = "../outlets" }\npsyche-cognition = { path = "../cognition" }')
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, name, 'other = { package = "psyche-runtime", path = "../runtime" }')
    assert any(f"psyche-{name} -> psyche-runtime as other" in error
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
    crate(workspace / "apps/psyche-core", "psyche-core",
          'psyche-model = { path = "../../crates/model" }\npsyche-record = { path = "../../crates/record" }')
    assert check_icarus_layers.check_repo(workspace) == []


@pytest.mark.parametrize("owner", ["model", "masking", "tools"])
@pytest.mark.parametrize("section", ["dependencies", "dev-dependencies", "build-dependencies"])
def test_no_workspace_member_can_import_the_application(
    workspace: Path, owner: str, section: str,
) -> None:
    crate(workspace / "apps/psyche-core", "psyche-core", 'psyche-types.workspace = true')
    crate(workspace / "crates/tools", "psyche-tools")
    assert check_icarus_layers.check_repo(workspace) == []
    header = "" if section == "dependencies" else f"[{section}]\n"
    add(workspace, owner, header + 'app = { package = "psyche-core", path = "../../apps/psyche-core" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-{owner} -> psyche-core as app" in error for error in errors)


@pytest.mark.parametrize("names", [("compact",), ("children",), ("compact", "children")])
def test_optional_layers_can_arrive_independently(workspace: Path, names: tuple[str, ...]) -> None:
    for name in names:
        crate(workspace / "crates" / name, f"psyche-{name}",
              'psyche-types.workspace = true\npsyche-outlets = { path = "../outlets" }')
    assert check_icarus_layers.check_repo(workspace) == []


@pytest.mark.parametrize("owner,peer", [("compact", "children"), ("children", "compact")])
def test_optional_layers_cannot_depend_on_each_other(workspace: Path, owner: str, peer: str) -> None:
    crate(workspace / "crates" / peer, f"psyche-{peer}")
    crate(workspace / "crates" / owner, f"psyche-{owner}",
          f'[dev-dependencies]\nother = {{ package = "psyche-{peer}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-{owner} -> psyche-{peer} as other" in error for error in errors)


@pytest.mark.parametrize("owner", ["types", "loop"])
def test_no_external_dependencies_in_pure_crates(workspace: Path, owner: str) -> None:
    add(workspace, owner, 'external-library = "1"')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-{owner} -> external-library" in error for error in errors)


@pytest.mark.parametrize("section", [
    "dev-dependencies",
    "build-dependencies",
    "target.'cfg(windows)'.dependencies",
])
def test_renamed_forbidden_dependency(workspace: Path, section: str) -> None:
    add(workspace, "model", f'[{section}]\ngate = {{ package = "psyche-permission", path = "../permission" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psyche-model -> psyche-permission as gate" in error for error in errors)


@pytest.mark.parametrize("name", ["unrelated", "psyche-types"])
def test_path_outside_workspace_even_with_allowed_name(workspace: Path, name: str) -> None:
    crate(workspace.parent / "outside", name)
    add(workspace, "outlets", f'other = {{ package = "{name}", path = "../../../outside", optional = true }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-outlets -> {name} as other" in error for error in errors)


def test_dev_cycle_through_masking(workspace: Path) -> None:
    add(workspace, "masking", '[dev-dependencies]\npsyche-record = { path = "../record" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("cycle" in e and "psyche-record" in e and "psyche-masking" in e for e in errors)


def test_cli_requires_every_layer(workspace: Path) -> None:
    (workspace / "crates/loop").rename(workspace / "removed")
    result = subprocess.run(
        [sys.executable, check_icarus_layers.__file__, "--root", workspace],
        capture_output=True, text=True,
    )
    assert result.returncode == 1
    assert "Add psyche-loop" in result.stderr


def test_core_can_bind_a_recovery_ledger_without_an_engine_importing_the_app(workspace: Path) -> None:
    manifest = workspace / "Cargo.toml"
    manifest.write_text(manifest.read_text().replace('["crates/*"]', '["crates/*", "apps/*"]'))
    crate(workspace / "crates/storage", "psyche-storage")
    crate(workspace / "apps/psyche-core", "psyche-core",
          'psyche-storage = { path = "../../crates/storage" }')
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, "storage", '[dev-dependencies]\npsyche-core = { path = "../../apps/psyche-core" }')
    errors = check_icarus_layers.check_repo(workspace)
    assert any("psyche-storage -> psyche-core" in error for error in errors)


def test_every_workspace_crate_is_listed_exactly_once() -> None:
    root = Path(check_icarus_layers.__file__).resolve().parents[2]
    members = {package["name"] for package in check_icarus_layers.packages(root)}
    assert members == set(check_icarus_layers.ALLOWED)
    assert check_icarus_layers.check_repo(root) == []


def test_an_unlisted_crate_fails_even_without_dependencies(workspace: Path) -> None:
    crate(workspace / "crates/newcomer", "psyche-newcomer")
    errors = check_icarus_layers.check_repo(workspace)
    assert len(errors) == 1
    assert "psyche-newcomer: list this crate in ALLOWED" in errors[0]


SEPARATE = ["behavior", "cognition", "world", "model", "storage", "method", "runtime"]


@pytest.mark.parametrize("owner,peer", [(a, b) for a in SEPARATE for b in SEPARATE if a != b])
def test_engines_and_the_runtime_never_depend_on_one_another(workspace: Path, owner: str, peer: str) -> None:
    for name in {owner, peer} - {"model"}:
        crate(workspace / "crates" / name, f"psyche-{name}")
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, owner, f'[dev-dependencies]\nother = {{ package = "psyche-{peer}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-{owner} -> psyche-{peer} as other (dev)" in error for error in errors)


def test_the_list_itself_cannot_join_two_engines(workspace: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    allowed = check_icarus_layers.ALLOWED
    monkeypatch.setitem(allowed, "psyche-runtime", allowed["psyche-runtime"] | {"psyche-model"})
    errors = check_icarus_layers.check_repo(workspace)
    assert errors == ["psyche-runtime -> psyche-model: remove this edge from ALLOWED. "
                      "Only an application may join the two."]


ENGINES = [name for name in SEPARATE if name != "runtime"]


@pytest.fixture
def assembly(workspace: Path) -> Path:
    crate(workspace / "crates/runtime", "psyche-runtime")
    crate(workspace / "crates/kit", "psyche-kit", 'psyche-runtime = { path = "../runtime" }')
    crate(workspace / "crates/second-core", "psyche-second-core",
          'psyche-runtime = { path = "../runtime" }\npsyche-kit = { path = "../kit" }')
    return workspace


def test_a_second_core_joins_the_runtime_and_the_kit(assembly: Path) -> None:
    assert check_icarus_layers.check_repo(assembly) == []


@pytest.mark.parametrize("peer", ENGINES)
@pytest.mark.parametrize("owner", ["kit", "second-core"])
def test_the_kit_and_the_second_core_bring_no_engine(assembly: Path, owner: str, peer: str) -> None:
    if peer != "model":
        crate(assembly / "crates" / peer, f"psyche-{peer}")
    add(assembly, owner, f'other = {{ package = "psyche-{peer}", path = "../{peer}" }}')
    errors = check_icarus_layers.check_repo(assembly)
    assert any(f"psyche-{owner} -> psyche-{peer} as other (normal)" in error for error in errors)


def test_only_kit_tests_may_drive_a_real_world(assembly: Path) -> None:
    crate(assembly / "crates/world", "psyche-world")
    dep = '[dev-dependencies]\npsyche-world = { path = "../world" }'
    add(assembly, "kit", dep)
    assert check_icarus_layers.check_repo(assembly) == []
    add(assembly, "second-core", dep)
    errors = check_icarus_layers.check_repo(assembly)
    assert len(errors) == 1 and "psyche-second-core -> psyche-world (dev)" in errors[0]


@pytest.mark.parametrize("owner", ["model", "world", "runtime"])
def test_no_engine_or_runtime_depends_on_the_kit(assembly: Path, owner: str) -> None:
    if owner == "world":
        crate(assembly / "crates/world", "psyche-world")
    # Cargo itself refuses a normal cycle, so the runtime could only try this in tests.
    add(assembly, owner, '[dev-dependencies]\npsyche-kit = { path = "../kit" }')
    errors = check_icarus_layers.check_repo(assembly)
    assert any(f"psyche-{owner} -> psyche-kit (dev)" in error for error in errors)


@pytest.mark.parametrize("owner", ["psyche-kit", "psyche-second-core"])
def test_the_list_itself_cannot_give_the_kit_an_engine(
    workspace: Path, monkeypatch: pytest.MonkeyPatch, owner: str,
) -> None:
    allowed = check_icarus_layers.ALLOWED
    monkeypatch.setitem(allowed, owner, allowed[owner] | {"psyche-world"})
    assert check_icarus_layers.check_repo(workspace) == [
        f"{owner} -> psyche-world: remove this edge from ALLOWED. A product brings its own engines."]


@pytest.mark.parametrize("name", ["masking", "contract", "method", "storage", "mock-gateway"])
def test_self_contained_crates_use_no_other_workspace_crate(workspace: Path, name: str) -> None:
    if name != "masking":
        crate(workspace / "crates" / name, f"psyche-{name}")
    assert check_icarus_layers.check_repo(workspace) == []
    add(workspace, name, "psyche-types.workspace = true")
    errors = check_icarus_layers.check_repo(workspace)
    assert any(f"psyche-{name} -> psyche-types" in error for error in errors)
