"""Exercise Psyche's workflow conditions with real change-classifier outputs."""

from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import psyche_lanes
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_WORKFLOW = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
_JOBS = _WORKFLOW["jobs"]
_LIMITS = YAML(typ="safe").load((_REPO / ".github/ci-stages.yml").read_text())
_INPUTS = _WORKFLOW["on"]["workflow_dispatch"]["inputs"]
_REQUIRED = {"checks": "Checks", "rust": "Rust", "postgres-seat": "PostgreSQL seat", "toolbox": "Toolbox"}
_RUST = {"rust-workspace", "rust-kits-icarus", "rust-kits-storage"}
_HEAVY = _RUST | {"postgres-seat-run"}
_FAST = {"changes", *_REQUIRED}
_FULL = _FAST | _HEAVY


def test_main_triggers_and_dispatch_choices():
    triggers = _WORKFLOW["on"]
    assert set(triggers) == {"pull_request", "push", "workflow_dispatch"}
    assert triggers["push"] == {"branches": ["main"]}
    assert triggers["pull_request"]["branches"] == ["main"]
    assert {"opened", "reopened", "synchronize", "ready_for_review"} <= set(triggers["pull_request"]["types"])
    assert not {"paths", "paths-ignore"} & triggers["pull_request"].keys()
    assert set(_INPUTS["only"]["options"]) == {"all", "checks", "rust", "toolbox"}
    assert _INPUTS["only"]["default"] == "all"
    assert _INPUTS["target"]["default"] == ""


def test_checks_and_classification_start_together_then_each_lane_runs_independently():
    assert set(_JOBS) == _FULL
    assert {job: _JOBS[job]["name"] for job in _REQUIRED} == _REQUIRED
    for job in ("checks", "changes"):
        assert not _JOBS[job].get("needs")
    for job in _HEAVY | {"toolbox"}:
        assert _JOBS[job]["needs"] == ["changes"], job
    assert set(_JOBS["rust"]["needs"]) == {"changes", *_RUST}
    assert set(_JOBS["postgres-seat"]["needs"]) == {"changes", "postgres-seat-run"}
    limits = _LIMITS["jobs"]
    assert limits.keys() == _JOBS.keys()
    for name, job in _JOBS.items():
        assert 0 < job["timeout-minutes"] <= limits[name], name
        assert "macos" not in job["runs-on"], name


@pytest.mark.parametrize(
    ("event", "paths", "only", "expected", "toolbox"),
    [
        ("pull_request", ["README.md", ".design-map/map.json"], None, _FAST, False),
        ("pull_request", ["tests/ci/test_ci_stages.py"], None, _FAST, False),
        ("pull_request", ["crates/loop/src/lib.rs"], None, _FAST | {"rust-workspace"}, False),
        ("pull_request", ["tests/icarus-kit/Cargo.toml"], None, _FAST | {"rust-kits-icarus"}, False),
        ("pull_request", ["tests/ledger-kit/Cargo.toml"], None, _FAST | {"rust-kits-storage"}, False),
        ("pull_request", ["tests/seat-kit/tests/postgres.rs"], None, _FAST | {"rust-kits-storage", "postgres-seat-run"}, False),
        ("pull_request", ["crates/method/skills/follow-playbook/scripts/watch-pr.ts"], None, _FAST, True),
        ("pull_request", [], None, _FULL, True),
        ("push", ["README.md"], None, _FULL, True),
        ("workflow_dispatch", ["README.md"], None, _FULL, True),
        ("workflow_dispatch", [], "checks", {"changes", "checks"}, False),
        ("workflow_dispatch", [], "rust", _FULL - {"checks", "toolbox"}, False),
        ("workflow_dispatch", [], "toolbox", {"changes", "toolbox"}, True),
    ],
)
def test_jobs_and_toolbox_steps_for_each_event(event, paths, only, expected, toolbox):
    inputs = {}
    if event == "workflow_dispatch":
        inputs = {key: value["default"] for key, value in _INPUTS.items()}
        if only:
            inputs["only"] = only
    [classifier] = [step for step in _JOBS["changes"]["steps"] if step.get("id") == "lanes"]
    github = {"event_name": event}
    assert gha.render(classifier["run"], {"github": github}) == (
        f'python3 scripts/ci/psyche_lanes.py --event "{event}" --base HEAD^1 --head HEAD'
    )
    lanes = psyche_lanes.classify(paths, event=event).outputs()
    steps = {"lanes": {"outputs": lanes}}
    outputs = {key: gha.render(expr, {"steps": steps}) for key, expr in _JOBS["changes"]["outputs"].items()}
    assert outputs == lanes
    ctx = {"github": github, "inputs": inputs, "needs": {"changes": {"outputs": outputs}},
           "__status__": {"cancelled": False}}
    started = {name for name, job in _JOBS.items() if gha.condition(job.get("if"), ctx)}
    assert started == expected

    def chain(name):
        job = _JOBS[name]
        preceding = (chain(dep) for dep in job.get("needs", []) if dep in started)
        return job["timeout-minutes"] + max(preceding, default=0)

    assert max(map(chain, started)) <= _LIMITS["budgets"][event]
    # Without a status function GitHub implicitly requires successful dependencies,
    # so a skipped worker would also suppress its required result.
    for gate in ("rust", "postgres-seat"):
        assert "cancelled()" in _JOBS[gate]["if"]
        assert not gha.condition(_JOBS[gate]["if"], {**ctx, "__status__": {"cancelled": True}})
    if "toolbox" in started:
        active = [step for step in _JOBS["toolbox"]["steps"] if gha.condition(step.get("if"), ctx)]
        if toolbox:
            assert any("node --test" in step.get("run", "") for step in active)
            assert any("bun test" in step.get("run", "") for step in active)
        else:
            assert [step.get("name") for step in active] == ["Skip notice"]


def test_script_suite_runs_without_exclusions_in_the_step_used_for_rollback():
    [step] = [step for step in _JOBS["checks"]["steps"] if step.get("name") == "Tests of the scripts"]
    assert "if" not in step and not step.get("continue-on-error")
    commands = [line.strip() for line in step["run"].splitlines()]
    assert "python3 -m pytest scripts/ci/test_public_names.py" in commands
    assert "python3 -m pytest tests/ci/" in commands
