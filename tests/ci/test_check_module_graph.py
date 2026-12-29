"""Tests for scripts/ci/check_module_graph.py."""

from __future__ import annotations

import json
from pathlib import Path

from scripts.ci import check_module_graph as mod

ROOT = Path(__file__).resolve().parents[2]


def _make_valid_repo(tmp: Path) -> dict:
    graph = json.loads((ROOT / mod.GRAPH_PATH).read_text(encoding="utf-8"))
    for entry in graph["modules"].values():
        for path in [entry["path"], *entry.get("additional_paths", [])]:
            (tmp / path).mkdir(parents=True, exist_ok=True)
    (tmp / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    return graph


def test_real_repository_checkout_passes() -> None:
    assert mod.check_repo(ROOT) == []


def test_seeded_cycle_fails_and_names_cycle(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["contracts"]["allowed_dependencies"] = ["core"]
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    assert any("cycle detected:" in err and "contracts" in err and "core" in err for err in errors), errors


def test_forbidden_edges_fail_invariants(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["cognition-engine"]["allowed_dependencies"] = ["contracts", "world-engine"]
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    errors = mod.check_repo(tmp_path)
    assert any("'cognition-engine' may not depend on sibling(s) world-engine" in err for err in errors), errors


def test_undeclared_cross_module_cargo_and_import_edges_fail(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    (tmp_path / "crates/storage" / "Cargo.toml").write_text(
        '[package]\nname = "storage"\nversion = "0.0.1"\n\n'
        '[dependencies]\nfoo = { path = "../../apps/psyche-core" }\n',
        encoding="utf-8",
    )
    script = tmp_path / "contracts" / "host" / "bad.ts"
    script.parent.mkdir()
    script.write_text(
        'import { x } from "../../crates/world/src/lib";\n',
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert any("crates/storage/Cargo.toml" in err and "storage-engine -> core" in err for err in errors), errors
    assert any(script.relative_to(tmp_path).as_posix() in err and "contracts -> world-engine" in err for err in errors), errors


def test_crate_paths_keep_their_module_owners(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["apps"]["allowed_dependencies"] = []
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph), encoding="utf-8")
    for owner, target in (("masking", "storage"), ("storage", "cognition"), ("cognition", "world")):
        (tmp_path / "crates" / owner / "Cargo.toml").write_text(
            f'[dependencies]\nother = {{ path = "../{target}" }}\n', encoding="utf-8"
        )
    scripts = tmp_path / "contracts" / "host"
    scripts.mkdir()
    (scripts / "imports.ts").write_text(
        'import "../../crates/method/skills/example";\n'
        'import "../../crates/recall-pg/src/lib";\n'
        'import "../../crates/mock-gateway/src/lib";\n',
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert len(errors) == 6, errors
    for edge in (
        "contracts -> storage-engine",
        "storage-engine -> cognition-engine",
        "cognition-engine -> world-engine",
        "contracts -> method-engine",
        "contracts -> postgres-seat",
        "contracts -> mock-gateway",
    ):
        assert any(edge in err for err in errors), errors


def test_live_core_and_engine_manifests_cannot_cross_boundaries(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    for owner, target in (("apps/psyche-core", "../../crates/mock-gateway"),
                          ("crates/world", "../../apps/psyche-core")):
        (tmp_path / owner / "Cargo.toml").write_text(
            f'[target.\'cfg(unix)\'.build-dependencies]\nother = {{ path = "{target}" }}\n'
        )
    errors = mod.check_repo(tmp_path)
    assert any("core -> mock-gateway" in err for err in errors), errors
    assert any("world-engine -> core" in err for err in errors), errors


def test_core_mock_gateway_is_only_allowed_for_tests(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    manifest = tmp_path / "apps/psyche-core/Cargo.toml"
    dep = 'mock = { path = "../../crates/mock-gateway" }'
    manifest.write_text(f"[dev-dependencies]\n{dep}\n")
    assert mod.check_repo(tmp_path) == []
    manifest.write_text(f"[dev-dependencies]\n{dep}\n[dependencies]\n{dep}\n")
    errors = mod.check_repo(tmp_path)
    assert len(errors) == 1 and "core -> mock-gateway" in errors[0], errors


def test_new_workspace_member_needs_a_module_owner(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    (tmp_path / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/new"]\n')
    assert any("crates/new" in error and "no owner" in error for error in mod.check_repo(tmp_path))


def test_only_used_workspace_dependencies_are_checked_relative_to_the_root(tmp_path: Path) -> None:
    _make_valid_repo(tmp_path)
    (tmp_path / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["crates/storage", "crates/world"]\n'
        '[workspace.dependencies]\nalias = { package = "psyche-world", path = "crates/world" }\n'
    )
    assert mod.check_repo(tmp_path) == []
    (tmp_path / "crates/storage/Cargo.toml").write_text(
        '[target.\'cfg(unix)\'.dev-dependencies]\nalias.workspace = true\n'
    )
    assert any("storage-engine -> world-engine" in error for error in mod.check_repo(tmp_path))


def test_path_alias_cannot_hide_a_module_owner(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["contracts"]["additional_paths"].append("crates/world/../storage")
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph))
    assert any("module path" in error for error in mod.check_repo(tmp_path))
