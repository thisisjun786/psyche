"""Feature branches validate the map. Only the main publisher writes its summary."""

import json
import os
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci.test_revert_search import green_repo  # noqa: F401

ROOT = Path(__file__).resolve().parents[2]


def workflow(name):
    return YAML(typ="safe").load((ROOT / ".github/workflows" / f"{name}.yml").read_text())


def test_card_and_checks_validate_the_same_map_without_requiring_a_committed_render():
    jobs = workflow("verify-card")["jobs"]
    assert jobs["verify-card"]["name"] == "Verify Card / Verify Card"
    assert jobs["verify-card"]["permissions"] == {"contents": "read"}
    assert jobs["comment"]["needs"] == "verify-card"
    assert not any("uses" in step for step in jobs["comment"]["steps"])
    checks = workflow("ci")["jobs"]["checks"]["steps"]
    assert any(step.get("run") == "bash scripts/ci/check_design_map.sh" for step in checks)
    assert not any("setup-node" in step.get("uses", "") for step in checks)


def test_workflows_use_local_tools_and_preserve_lint_checks():
    for path in (ROOT / ".github/workflows").glob("*.yml"):
        assert "thisisjun786/design-map" not in path.read_text()
    for name in ("verify-card", "review-gate", "sync-design-map-doc", "scope-canary", "report-scope-canary", "lint-workflows"):
        assert "setup-node" not in (ROOT / ".github/workflows" / f"{name}.yml").read_text()
    lint = workflow("lint-workflows")["jobs"]["lint-workflows"]
    assert lint["name"] == "Lint Workflows / Lint GitHub Workflows (actionlint + zizmor)"
    assert {step.get("id") for step in lint["steps"]} >= {"actionlint", "zizmor"}


def test_only_main_can_publish_and_only_the_summary_can_be_committed():
    sync = workflow("sync-design-map-doc")
    assert sync["on"]["push"]["branches"] == ["main"]
    assert ".design-map/**" in sync["on"]["push"]["paths"]
    assert "pull_request" not in sync["on"]
    job = sync["jobs"]["sync"]
    assert job["if"] == "github.ref == 'refs/heads/main'"
    assert job["concurrency"]["cancel-in-progress"] is False
    assert job["permissions"] == {"contents": "read"}
    steps = job["steps"]
    checkout, _, render, publish, merge = steps
    assert checkout["with"]["ref"] == "main"
    assert render["run"] == "bash scripts/ci/check_design_map.sh --write-doc"
    assert publish["with"]["add-paths"] == "docs/DESIGN-MAP.md"
    assert publish["with"]["token"] == merge["env"]["GH_TOKEN"] == "${{ secrets.DESIGN_MAP_SYNC_TOKEN }}"
    assert publish["with"]["base"] == "main"
    assert publish["with"]["branch"] != "main"
    assert "--auto" in merge["run"] and "--match-head-commit" in merge["run"]


@pytest.mark.parametrize("option", [None, "--root", "--repo"])
@pytest.mark.parametrize("publish", [False, True])
def test_the_renderer_and_verifier_use_the_same_checkout(tmp_path, option, publish):
    # Record each CLI argument without building the workspace during unit tests.
    script = ROOT / "scripts/ci/check_design_map.sh"
    root = str(tmp_path / "other checkout") if option else "."
    args = [option, root] if option else []
    if publish:
        args.insert(0, "--write-doc")
    result = subprocess.run(
        ["bash", "-c", r"""
            git() { exit 97; }
            node() { exit 98; }
            cargo() {
                [[ "$*" == "run --locked --quiet -p psys-method --bin psyche-design-map -- "* ]] || exit 99
                shift 8; printf '%s\t' "$@"; echo; }
            source "$0"
        """, str(script), *args],
        env={**os.environ, "RUNNER_TEMP": str(tmp_path)},
        text=True, capture_output=True, check=True,
    )
    check, build, verify = [line.rstrip().split("\t") for line in result.stdout.splitlines()]
    assert check == ["check", "--dir", root]
    assert build[:3] == ["doc", "--dir", root]
    doc = build[build.index("--doc") + 1]
    if publish:
        assert doc == "docs/DESIGN-MAP.md"
    else:
        assert Path(doc).is_relative_to(tmp_path)
    assert verify == ["check", "--dir", root, "--check-doc", "--doc", doc]


@pytest.mark.parametrize("named, repo, refused", [
    ("commit", "o/r", False),
    ("invented", "o/r", True),
    ("tree", "o/r", True),
    ("invented", "o/elsewhere", False),
])
def test_a_shallow_checkout_asks_its_origin_for_the_proof_commits(tmp_path, named, repo, refused):
    def git(*args):
        return subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t", "-c", "commit.gpgsign=false", *args],
            check=True, capture_output=True, text=True,
        ).stdout.strip()

    origin, root = tmp_path / "origin", tmp_path / "shallow"
    git("init", "--quiet", str(origin))
    git("-C", str(origin), "commit", "--quiet", "--allow-empty", "-m", "proved")
    shas = {"commit": git("-C", str(origin), "rev-parse", "HEAD"), "invented": "1" * 40,
            "tree": git("-C", str(origin), "rev-parse", "HEAD^{tree}")}
    (origin / ".design-map").mkdir()
    card = {"target_repo": repo, "proof": {"commit": shas[named]}}
    unproved = {"target_repo": "o/r"}
    design = {"project": {"repo": "o/r"}, "items": [card, unproved]}
    (origin / ".design-map/map.json").write_text(json.dumps(design))
    git("-C", str(origin), "add", ".")
    git("-C", str(origin), "commit", "--quiet", "-m", "later")
    git("clone", "--quiet", "--depth=1", origin.as_uri(), str(root))
    result = subprocess.run(
        ["bash", "-c", 'cargo() { :; }; source "$0" --root "$1"',
         str(ROOT / "scripts/ci/check_design_map.sh"), str(root)],
        env={**os.environ, "RUNNER_TEMP": str(tmp_path)}, text=True, capture_output=True,
    )
    assert result.returncode == int(refused), result.stderr
    assert ("Cannot confirm every proof commit" in result.stderr) == refused


@pytest.mark.parametrize("args", [["--root"], ["--repo", "--write-doc"], ["--unknown"]])
def test_bad_arguments_never_fall_back_to_the_current_checkout(args):
    result = subprocess.run(
        ["bash", "-c", 'cargo() { exit 99; }; source "$0"', str(ROOT / "scripts/ci/check_design_map.sh"), *args],
        text=True, capture_output=True,
    )
    assert result.returncode == 2
    assert "Usage:" in result.stderr


@pytest.mark.parametrize("existing", [False, True])
def test_sticky_card_only_updates_its_own_comment(existing):
    step, = workflow("verify-card")["jobs"]["comment"]["steps"]
    marker = "<!-- design-map-verify-card -->"
    comments = [{"user": {"login": "author"}, "body": marker, "id": 3}]
    if existing:
        comments.append({"user": {"login": "github-actions[bot]"}, "body": marker, "id": 4})
    body = marker + "\n### Verify Card — FAIL\n\n    $HOME `sample`"
    gh = r'''gh() {
        if [[ "$2" == "--paginate" ]]; then
            printf '%s\n' "$PAGES"
        else
            echo "$4 $5"
            cat
        fi
    }
    '''
    result = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", gh + step["run"]], check=True, capture_output=True, text=True,
        env={**os.environ, "PR": "17", "GITHUB_REPOSITORY": "o/r", "BODY_JSON": json.dumps(body),
             "PAGES": json.dumps([[comment] for comment in comments])},
    )
    request, payload = result.stdout.split("\n", 1)
    assert request == ("PATCH repos/o/r/issues/comments/4" if existing else "POST repos/o/r/issues/17/comments")
    assert json.loads(payload) == {"body": body}


def test_card_excludes_base_changes_after_the_pr_event(green, tmp_path, monkeypatch):
    from scripts.ci import verify_card
    from tests.ci.test_revert_search import merge

    merge(green, "new-main", ".github/workflows/other.yml")
    _, head = merge(green, "feature", "contracts/change.json")
    event = {"pull_request": {"base": {"sha": green}, "head": {"sha": head}}}
    (tmp_path / "event").write_text(json.dumps(event))
    cargo = tmp_path / "cargo"
    cargo.write_text("#!/bin/sh\nexit 0\n")
    cargo.chmod(0o755)
    monkeypatch.setenv("PATH", f"{tmp_path}{os.pathsep}{os.environ['PATH']}")
    for key, value in {"GITHUB_EVENT_PATH": "event", "GITHUB_SERVER_URL": "https://github.com",
                       "GITHUB_REPOSITORY": "o/r", "GITHUB_RUN_ID": "1", "GITHUB_OUTPUT": "output",
                       "GITHUB_STEP_SUMMARY": "summary"}.items():
        monkeypatch.setenv(key, value)
    assert verify_card.main() == 0
    summary = (tmp_path / "summary").read_text()
    assert "contracts/change.json" in summary
    assert "other.yml" not in summary
