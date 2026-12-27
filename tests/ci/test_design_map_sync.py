"""Feature branches validate the map. Only the main publisher writes its summary."""

from pathlib import Path

from ruamel.yaml import YAML

ROOT = Path(__file__).resolve().parents[2]


def workflow(name):
    return YAML(typ="safe").load((ROOT / ".github/workflows" / f"{name}.yml").read_text())


def test_card_and_checks_validate_the_same_map_without_requiring_a_committed_render():
    card = workflow("verify-card")["jobs"]["verify-card"]
    assert card["with"]["design_map_check"] is True
    assert card["with"]["check_doc"] is False
    checks = workflow("ci")["jobs"]["checks"]["steps"]
    assert any(step.get("run") == "bash scripts/ci/check_design_map.sh" for step in checks)
    script = (ROOT / "scripts/ci/check_design_map.sh").read_text()
    assert card["with"]["design_map_ref"] == card["uses"].split("@")[1]
    assert card["with"]["design_map_ref"] in script


def test_only_main_can_publish_and_only_the_summary_can_be_committed():
    sync = workflow("sync-design-map-doc")
    assert sync["on"]["push"]["branches"] == ["main"]
    assert ".design-map/**" in sync["on"]["push"]["paths"]
    assert "pull_request" not in sync["on"]
    assert sync["concurrency"]["cancel-in-progress"] is False
    steps = sync["jobs"]["sync"]["steps"]
    checkout, _, render, publish, merge = steps
    assert checkout["with"]["ref"] == "main"
    assert render["run"] == "bash scripts/ci/check_design_map.sh --write-doc"
    assert publish["with"]["add-paths"] == "docs/DESIGN-MAP.md"
    assert publish["with"]["base"] == "main"
    assert publish["with"]["branch"] != "main"
    assert "--auto" in merge["run"] and "--match-head-commit" in merge["run"]
