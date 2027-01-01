"""Replay the main failure detector and the PR classifier it sends to Scope Canary."""

import json
import os
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
CI = YAML(typ="safe").load(WORKFLOWS / "ci.yml")["jobs"]
JOBS = YAML(typ="safe").load(WORKFLOWS / "scope-canary.yml")["jobs"]


@pytest.mark.parametrize("job,conclusion,expected", [
    *((f"rust-workspace:{n}", "failure", "rust_workspace") for n in range(1, 5)),
    ("rust-umbrella", "failure", "rust_workspace"),
    ("toolbox", "timed_out", "toolbox"),
    ("rust-kits-icarus", "failure", "rust_kits_icarus"),
    ("rust-kits-storage", "timed_out", "rust_kits_storage"),
    *((f"postgres-seat-run:{n}", "failure", "postgres") for n in range(1, 4)),
    ("postgres-update-run", "failure", "postgres_update"),
    ("postgres-seat", "failure", "postgres"),
    ("rust", "failure", None),
    ("postgres-seat-run", "success", None),
])
def test_only_the_failed_lane_is_reclassified(job, conclusion, expected, tmp_path):
    detect = JOBS["detect"]
    step, = detect["steps"]
    run = {"id": 42, "run_attempt": 2, "head_branch": "main", "event": "push",
           "path": ".github/workflows/ci.yml", "conclusion": "failure"}
    context = {"github": {"event": {"workflow_run": run, "repository": {"default_branch": "main"}}}}
    assert gha.condition(detect["if"], context)
    output = tmp_path / "output"
    # Supply the Actions API response on stdin. Run the actual Bash and jq filters.
    gh = """gh() {
      [[ "$3" == "repos/o/r/actions/runs/42/attempts/2/jobs?per_page=100" ]] || exit 1
      cat
    }
    """
    job, _, shard = job.partition(":")
    shards = CI[job].get("strategy", {}).get("matrix", {}).get("shard", [1])
    job_name = gha.render(CI[job]["name"], {"github": {"event_name": "push"},
                                           "matrix": {"shard": int(shard or 1)}, "strategy": {"job-total": len(shards)}})
    subprocess.run(
        ["bash", "-c", gh + step["run"]], check=True, text=True,
        input=json.dumps({"name": job_name, "conclusion": conclusion}),
        env={**os.environ, "GITHUB_REPOSITORY": "o/r", "GITHUB_OUTPUT": str(output),
             **{k: str(gha.render(v, context)) for k, v in step["env"].items() if k != "GH_TOKEN"}},
    )
    values = dict(line.split("=", 1) for line in output.read_text().splitlines())
    steps = {step["id"]: {"outputs": values}}
    outputs = {key: gha.render(expr, {"steps": steps}) for key, expr in detect["outputs"].items()}
    needs = {"needs": {"detect": {"outputs": outputs}}}
    active = [call for call in JOBS.values() if "uses" in call and gha.condition(call["if"], needs)]
    if expected is None:
        assert not active
        return
    call, = active
    inputs = call["with"]
    assert inputs["failed_lane"] == expected
    assert gha.render(inputs["failed_run_id"], needs) == "42"
    assert call["uses"] == "./.github/workflows/report-scope-canary.yml"
    assert call["name"] == f"Scope Canary ({expected})"
    assert call["permissions"] == {
        "contents": "read", "actions": "read", "issues": "write", "pull-requests": "write",
    }
