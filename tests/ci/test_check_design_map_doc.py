"""Tests for scripts/ci/check_design_map_doc.py."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

from ruamel.yaml import YAML

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "scripts" / "ci" / "check_design_map_doc.py"

sys.path.insert(0, str(REPO / "scripts" / "ci"))
import check_design_map_doc as mod


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *args],
        cwd=repo, check=True, capture_output=True, text=True,
    ).stdout.strip()


def _make_pr_repo(tmp_path: Path, changed_files: dict[str, str]) -> Path:
    _git(tmp_path, "init", "--quiet", "-b", "main")
    (tmp_path / "docs").mkdir()
    (tmp_path / ".design-map").mkdir()
    (tmp_path / "docs/DESIGN-MAP.md").write_text("# Design Map\nv1\n", encoding="utf-8")
    (tmp_path / ".design-map/map.json").write_text("{}\n", encoding="utf-8")
    _git(tmp_path, "add", ".")
    _git(tmp_path, "commit", "--quiet", "-m", "base")
    for rel, content in changed_files.items():
        path = tmp_path / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    _git(tmp_path, "add", ".")
    _git(tmp_path, "commit", "--quiet", "-m", "pr change")
    return tmp_path


def _run(repo: Path, *, event: str, head_ref: str) -> tuple[int, str]:
    proc = subprocess.run(
        [
            sys.executable, str(SCRIPT),
            "--repo", str(repo),
            "--base", "HEAD^1",
            "--head", "HEAD",
            "--event", event,
            "--head-ref", head_ref,
        ],
        capture_output=True, text=True, check=False,
    )
    return proc.returncode, proc.stdout + proc.stderr


def test_feature_pr_editing_design_map_doc_fails_with_nonzero_exit(tmp_path: Path) -> None:
    repo = _make_pr_repo(tmp_path, {"docs/DESIGN-MAP.md": "# Design Map\nv2\n"})
    code, out = _run(repo, event="pull_request", head_ref="feat/my-change")
    assert code == 1
    assert "docs/DESIGN-MAP.md" in out
    assert mod.ALLOWED_BRANCH in out


def test_feature_pr_editing_only_source_map_passes(tmp_path: Path) -> None:
    repo = _make_pr_repo(tmp_path, {".design-map/map.json": '{"items": []}\n'})
    code, out = _run(repo, event="pull_request", head_ref="feat/my-change")
    assert code == 0, out


def test_summary_publisher_branch_may_update_design_map_doc(tmp_path: Path) -> None:
    repo = _make_pr_repo(tmp_path, {"docs/DESIGN-MAP.md": "# Design Map\nv2\n"})
    code, out = _run(repo, event="pull_request", head_ref=mod.ALLOWED_BRANCH)
    assert code == 0, out


def test_push_event_allows_merged_summary_commit(tmp_path: Path) -> None:
    repo = _make_pr_repo(tmp_path, {"docs/DESIGN-MAP.md": "# Design Map\nv2\n"})
    code, out = _run(repo, event="push", head_ref="")
    assert code == 0, out


def test_allowed_branch_matches_sync_workflow_and_ci_wires_check() -> None:
    sync = YAML(typ="safe").load((REPO / ".github/workflows/sync-design-map-doc.yml").read_text(encoding="utf-8"))
    publish_step = next(s for s in sync["jobs"]["sync"]["steps"] if s.get("id") == "summary")
    assert publish_step["with"]["branch"] == mod.ALLOWED_BRANCH

    ci = YAML(typ="safe").load((REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8"))
    checks = ci["jobs"]["checks"]["steps"]
    assert any("scripts/ci/check_design_map_doc.py" in step.get("run", "") for step in checks)
