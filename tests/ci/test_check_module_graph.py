"""Tests for scripts/ci/check_module_graph.py."""

from __future__ import annotations

import json
import shutil
from pathlib import Path

from scripts.ci import check_module_graph as mod

ROOT = Path(__file__).resolve().parents[2]


def _make_valid_repo(tmp: Path) -> dict:
    graph = json.loads((ROOT / mod.GRAPH_PATH).read_text(encoding="utf-8"))
    for entry in graph["modules"].values():
        if entry["path"] is not None:
            (tmp / entry["path"]).mkdir(parents=True, exist_ok=True)
    (tmp / mod.GRAPH_PATH).write_text(json.dumps(graph, indent=2), encoding="utf-8")
    return graph


def test_checkout_with_legacy_services_module_passes(tmp_path: Path) -> None:
    # Preserve real module paths and dependencies, adding only the retired services tree.
    graph = _make_valid_repo(tmp_path)
    for name, entry in graph["modules"].items():
        if name != "services":
            assert (ROOT / entry["path"]).is_dir()
    for _, manifest in mod._CARGO_MANIFESTS:
        if (ROOT / manifest).is_file():
            (tmp_path / manifest).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / manifest, tmp_path / manifest)
    for _, directory, _ in mod._SCRIPT_SCANS:
        if (ROOT / directory).is_dir():
            shutil.copytree(ROOT / directory, tmp_path / directory)
    assert mod.check_repo(tmp_path) == []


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
        '[dependencies]\nfoo = { path = "../../core" }\n',
        encoding="utf-8",
    )
    script = tmp_path / "apps" / "scripts" / "bad.ts"
    script.parent.mkdir()
    script.write_text(
        'import { x } from "../../crates/world/src/lib";\n',
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert any("crates/storage/Cargo.toml" in err and "storage-engine -> core" in err for err in errors), errors
    assert any(script.relative_to(tmp_path).as_posix() in err and "apps -> world-engine" in err for err in errors), errors


def test_crate_paths_keep_their_module_owners(tmp_path: Path) -> None:
    graph = _make_valid_repo(tmp_path)
    graph["modules"]["apps"]["allowed_dependencies"] = []
    (tmp_path / mod.GRAPH_PATH).write_text(json.dumps(graph), encoding="utf-8")
    (tmp_path / "crates/masking").mkdir()
    for owner, target in (("masking", "storage"), ("storage", "cognition"), ("cognition", "world")):
        (tmp_path / "crates" / owner / "Cargo.toml").write_text(
            f'[dependencies]\nother = {{ path = "../{target}" }}\n', encoding="utf-8"
        )
    scripts = tmp_path / "apps" / "scripts"
    scripts.mkdir()
    (scripts / "imports.ts").write_text(
        'import "../../crates/method/skills/example";\n'
        'import "../../crates/masking/src/lib";\n'
        'import "../../crates/mock-gateway/src/lib";\n',
        encoding="utf-8",
    )
    errors = mod.check_repo(tmp_path)
    assert len(errors) == 5, errors
    for edge in (
        "contracts -> storage-engine",
        "storage-engine -> cognition-engine",
        "cognition-engine -> world-engine",
        "apps -> method-engine",
        "apps -> contracts",
    ):
        assert any(edge in err for err in errors), errors
