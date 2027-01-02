"""Check CI event coverage and dependency-chain budgets against the live workflow."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import psyche_lanes, revert_status
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_WORKFLOW = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
_JOBS = _WORKFLOW["jobs"]
_DECLARED = YAML(typ="safe").load((_REPO / ".github/ci-stages.yml").read_text(encoding="utf-8"))
_INPUTS = _WORKFLOW["on"]["workflow_dispatch"]["inputs"]
_REQUIRED = {"checks": "Checks", "rust": "Rust", "postgres-seat": "PostgreSQL seat", "toolbox": "Toolbox"}
_RUST = {"rust-workspace", "rust-umbrella", "rust-kits-icarus", "rust-kits-storage"}
_POSTGRES = {"postgres-seat-run", "postgres-update-run"}
_HEAVY = _RUST | _POSTGRES
_FAST = {"changes", *_REQUIRED}
_FULL = _FAST | _HEAVY
_STAGES = ("pull_request", "push", "workflow_dispatch")
_SELECTIONS = {
    "all": set(_JOBS),
    "checks": {"changes", "checks"},
    "rust": {
        "changes", "rust-workspace", "rust-umbrella", "rust-kits-icarus", "rust-kits-storage",
        "rust", *_POSTGRES, "postgres-seat",
    },
    "toolbox": {"changes", "toolbox"},
}


def started(event: str, only: str = "all", path: str = ".github/workflows/ci.yml") -> set[str]:
    """Replay job conditions with the real classifier and successful prerequisites."""
    outputs = psyche_lanes.classify([path], event=event).outputs()
    needs = {name: {"result": "success"} for name in _JOBS}
    needs["changes"]["outputs"] = {key: outputs[key] for key in _JOBS["changes"]["outputs"]}
    ctx = {
        "github": {"event_name": event},
        "inputs": {"only": only} if event == "workflow_dispatch" else {},
        "needs": needs,
        "__status__": {"cancelled": False, "always": True},
    }
    return {name for name, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_events_and_manual_choices_match_the_workflow():
    assert _WORKFLOW["on"]["push"] == {"branches": ["main"]}
    trigger = _WORKFLOW["on"]["pull_request"]
    assert trigger["branches"] == ["main"]
    assert {"opened", "reopened", "synchronize", "ready_for_review"} <= set(trigger["types"])
    assert not {"paths", "paths-ignore"} & trigger.keys()
    assert _INPUTS["target"]["default"] == ""
    assert set(_WORKFLOW["on"]) == set(_DECLARED["budgets"]) == set(_STAGES)
    only = _WORKFLOW["on"]["workflow_dispatch"]["inputs"]["only"]
    assert only["default"] == "all"
    assert set(only["options"]) == set(_SELECTIONS)


@pytest.mark.parametrize("only", _SELECTIONS)
def test_manual_selection_starts_only_requested_jobs(only):
    assert started("workflow_dispatch", only) == _SELECTIONS[only]


def test_design_map_pull_request_keeps_summary_jobs_and_skips_heavy_rust_jobs():
    # A status check overrides the implicit success() when a dependency is skipped.
    for summary in ("rust", "postgres-seat"):
        assert "!cancelled()" in _JOBS[summary]["if"]
    assert started("pull_request", path=".design-map/map.json") == {
        "changes", "checks", "rust", "postgres-seat", "toolbox",
    }


def longest_chain(event: str) -> tuple[int, list[str]]:
    jobs, running, memo = _DECLARED["jobs"], started(event), {}

    def chain(name: str) -> tuple[int, list[str]]:
        if name not in memo:
            needs = _JOBS[name].get("needs", [])
            before = max((chain(n) for n in ([needs] if isinstance(needs, str) else needs) if n in running),
                         default=(0, []))
            memo[name] = (before[0] + jobs[name]["minutes"], [*before[1], name])
        return memo[name]

    return max(chain(name) for name in running)


def test_every_job_has_one_row_with_its_stages_and_reserved_minutes():
    assert set(_DECLARED["jobs"]) == set(_JOBS)
    for name, row in _DECLARED["jobs"].items():
        assert set() < set(row["stages"]) <= set(_STAGES), name
        assert 0 < row["minutes"] == _JOBS[name]["timeout-minutes"], name


@pytest.mark.parametrize("event", _STAGES)
def test_the_declared_stages_are_the_events_that_start_each_job(event):
    declared = {name for name, row in _DECLARED["jobs"].items() if event in row["stages"]}
    assert started(event) == declared


@pytest.mark.parametrize("event", _STAGES)
def test_no_stage_passes_its_budget(event):
    minutes, chain = longest_chain(event)
    assert minutes <= _DECLARED["budgets"][event], f"{event}: {minutes} min along {' -> '.join(chain)}"


def test_a_pull_request_runs_no_macos_job():
    assert not {name for name in started("pull_request") if "macos" in str(_JOBS[name]["runs-on"])}


def test_checks_and_classification_start_together_then_each_lane_runs_independently():
    assert set(_JOBS) == _FULL
    assert {job: _JOBS[job]["name"] for job in _REQUIRED} == _REQUIRED
    for job in ("checks", "changes"):
        assert not _JOBS[job].get("needs")
    for job in _HEAVY | {"toolbox"}:
        assert _JOBS[job]["needs"] == ["changes"], job
    assert set(_JOBS["rust"]["needs"]) == {"changes", *_RUST}
    assert set(_JOBS["postgres-seat"]["needs"]) == {"changes", *_POSTGRES}


@pytest.mark.parametrize(
    ("event", "paths", "only", "expected", "toolbox"),
    [
        ("pull_request", ["README.md", ".design-map/map.json"], None, _FAST, False),
        ("pull_request", ["tests/ci/test_ci_stages.py"], None, _FAST, False),
        ("pull_request", ["crates/loop/src/lib.rs"], None, _FAST | {"rust-workspace", "rust-umbrella"}, False),
        ("pull_request", ["tests/icarus-kit/Cargo.toml"], None, _FAST | {"rust-kits-icarus"}, False),
        ("pull_request", ["tests/ledger-kit/Cargo.toml"], None, _FAST | {"rust-kits-storage"}, False),
        ("pull_request", ["tests/seat-kit/tests/postgres.rs"], None, _FAST | {"rust-kits-storage", "postgres-seat-run"}, False),
        ("pull_request", ["crates/packs/psys-pack-coding/skills/follow-playbook/scripts/watch-pr.ts"], None, _FAST, True),
        ("pull_request", [], None, _FULL, True),
        ("push", ["README.md"], None, _FULL, True),
        ("workflow_dispatch", ["README.md"], None, _FULL, True),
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
    assert "python3 -m pytest -n 4 --dist worksteal tests/ci/" in commands
    assert "python3 -m pytest tests/ci/scope_canary_report.py" in commands


@pytest.mark.parametrize("results, expected", [
    ("0", ["install"]),
    ("1 0 0", ["install", "update", "install"]),
    ("1 1", ["install", "update"]),
    ("1 0 1", ["install", "update", "install"]),
])
def test_linker_refreshes_stale_indexes_once_and_propagates_failure(results, expected):
    commands = set()
    for job in _HEAVY:
        step, = [s for s in _JOBS[job]["steps"] if s.get("name") == "Install mold linker"]
        commands.add(step["run"])
    command, = commands
    stub = """
    results=($RESULTS)
    sudo() {
        echo "$2"
        local status=${results[0]}
        results=("${results[@]:1}")
        return "$status"
    }
    """
    run = subprocess.run(["bash", "-eu", "-c", stub + command], env={"RESULTS": results},
                         capture_output=True, text=True)
    assert run.stdout.splitlines() == expected
    assert run.returncode == int(results[-1])


@pytest.mark.parametrize("event", _STAGES)
def test_workspace_checks_run_once_and_cover_all_partitions(event):
    job = _JOBS["rust-workspace"]
    ctx = {"github": {"event_name": event}}
    shards = job["strategy"]["matrix"]["shard"]
    assert shards == [1, 2, 3, 4]
    assert job["strategy"]["fail-fast"] is False
    ctx["strategy"] = {"job-total": len(shards)}
    steps = {step["name"]: step for step in job["steps"] if "name" in step}
    for name, partition in (
        ("Check formatting", 1),
        ("Check dependencies", 1),
        ("Test workspace doctests", 1),
        ("Lint workspace", 2),
    ):
        active = [n for n in shards if gha.condition(steps[name].get("if"), {**ctx, "matrix": {"shard": n}})]
        assert active == [partition], name
    for n in shards:
        context = {**ctx, "matrix": {"shard": n}}
        test, = [step for step in job["steps"] if "cargo nextest run" in step.get("run", "")
                 and gha.condition(step.get("if"), context)]
        env = {key: str(gha.render(expr, context)) for key, expr in test["env"].items()}
        command = 'cargo() { printf "%s\\n" "$@"; }\n' + test["run"]
        args = subprocess.check_output(["bash", "-eu", "-c", command], env=env, text=True).splitlines()
        if n > 2:
            # An executable test can run before any suite that builds the worker.
            assert args[:6] == ["build", "--locked", "-p", "psys-tools", "--bin", "psyche-worker"]
            args = args[6:]
        scope = (["--workspace", "--exclude", "psys", "--exclude", "psys-evaluation", "--features", "psys-mind-cli/test-embed,psyche-system/full"]
                 if n <= 2 else ["-p", "psys", "-p", "psys-evaluation"])
        assert args == ["nextest", "run", "--locked", *scope,
                        "--partition", f"hash:{(n - 1) % 2 + 1}/2", "--no-tests", "fail"]
    core, = [step for step in _JOBS["rust-umbrella"]["steps"] if "--test-second-core" in step.get("run", "")]
    assert "if" not in core and not core.get("continue-on-error")


@pytest.mark.parametrize("event", _STAGES)
def test_postgres_suites_run_once_on_isolated_servers(event):
    job = _JOBS["postgres-seat-run"]
    shards = job["strategy"]["matrix"]["shard"]
    assert shards == [1, 2, 3] and job["strategy"]["fail-fast"] is False
    assert "postgres" in job["services"]
    suites = [step for step in job["steps"] if "cargo test" in step.get("run", "") or ".sh" in step.get("run", "")]
    assert len(suites) >= 22
    for step in suites:
        active = [n for n in shards if gha.condition(step.get("if"), {
            "github": {"event_name": event}, "matrix": {"shard": n},
        })]
        assert len(active) == 1 and not step.get("continue-on-error"), step["name"]


@pytest.mark.parametrize("event", ["push", "workflow_dispatch"])
def test_revert_requires_every_matrix_job_by_its_exact_name(event):
    expected = []
    for key in _HEAVY:
        job = _JOBS[key]
        shards = job.get("strategy", {}).get("matrix", {}).get("shard", [1])
        for n in shards:
            ctx = {"github": {"event_name": event}, "matrix": {"shard": n}, "strategy": {"job-total": len(shards)}}
            expected.append((gha.render(job["name"], ctx), "Rust" if key in _RUST else "PostgreSQL seat"))
    assert sorted(expected) == sorted(revert_status.RUST_LANES.values())


@pytest.mark.parametrize("paths, expected", [
    ([], _HEAVY),
    (["docs/guide.md"], set()),
    (["tests/seat-kit/tests/postgres.rs"], {"postgres-seat-run", "rust-kits-storage"}),
    (["apps/psyche-core/tests/git.rs"], {"rust-workspace", "rust-umbrella", "postgres-seat-run"}),
    (["apps/psyche-core/tests/git.rs", "apps/psyche-core/src/update.rs"],
     {"rust-workspace", "rust-umbrella", *_POSTGRES}),
    (["Cargo.lock"], _HEAVY),
])
@pytest.mark.parametrize("event", _STAGES)
def test_summaries_require_exactly_the_selected_jobs(paths, expected, event):
    if event != "pull_request":
        expected = _HEAVY
    lanes = psyche_lanes.classify(paths, event=event).outputs()
    needs = {"changes": {"result": "success", "outputs": lanes}}
    ctx = {"github": {"event_name": event}, "inputs": {"only": "all"}, "needs": needs}
    for job in _HEAVY:
        assert gha.condition(_JOBS[job]["if"], ctx) == (job in expected)
        needs[job] = {"result": "success" if job in expected else "skipped"}
    for gate in ("rust", "postgres-seat"):
        step, = _JOBS[gate]["steps"]
        for job in _JOBS[gate]["needs"]:
            wanted = needs[job]["result"]
            for result in ("success", "skipped", "failure", "cancelled"):
                needs[job]["result"] = result
                env = {key: gha.render(expr, ctx) for key, expr in step["env"].items()}
                status = subprocess.run(["bash", "-eu", "-c", step["run"]], env=env, capture_output=True)
                assert (status.returncode == 0) == (wanted == result), (gate, job, result)
            needs[job]["result"] = wanted


def test_revert_probe_checks_an_older_checkout_without_an_update_output():
    # A dispatch uses today's workflow and the suspect revision's classifier.
    lanes = psyche_lanes.classify([], event="workflow_dispatch").outputs()
    del lanes["postgres_update"]
    steps = {"lanes": {"outputs": lanes}}
    outputs = {key: gha.render(expr, {"steps": steps}) for key, expr in _JOBS["changes"]["outputs"].items()}
    needs = {"changes": {"outputs": outputs, "result": "success"}}
    ctx = {"github": {"event_name": "workflow_dispatch"}, "inputs": {"only": "rust"}, "needs": needs}
    for job in _POSTGRES:
        assert gha.condition(_JOBS[job]["if"], ctx)
        needs[job] = {"result": "success"}
    step, = _JOBS["postgres-seat"]["steps"]
    env = {key: gha.render(expr, ctx) for key, expr in step["env"].items()}
    subprocess.run(["bash", "-eu", "-c", step["run"]], env=env, check=True)
