"""Replay the main failure detector and the PR classifier it sends to Scope Canary."""

import json
import os
import shlex
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import psyche_lanes
from tests.ci import _gha_expr as gha

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
CI = YAML(typ="safe").load(WORKFLOWS / "ci.yml")["jobs"]
JOBS = YAML(typ="safe").load(WORKFLOWS / "scope-canary.yml")["jobs"]


@pytest.mark.parametrize("job,conclusion,expected", [
    ("rust-kits-icarus", "failure", "rust_kits_icarus"),
    ("rust-kits-storage", "timed_out", "rust_kits_storage"),
    ("postgres-seat-run", "failure", "postgres"),
    ("postgres-update-run", "failure", "postgres"),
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
    subprocess.run(
        ["bash", "-c", gh + step["run"]], check=True, text=True,
        input=json.dumps({"name": CI[job]["name"], "conclusion": conclusion}),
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
    assert call["uses"] == "thisisjun786/design-map/.github/workflows/reusable-scope-canary.yml@" + inputs["design_map_ref"]
    for path, selected in [("crates/loop/src/lib.rs", "false"), ("Cargo.lock", "true")]:
        result = subprocess.run(shlex.split(inputs["classifier_cmd"]), input=path + "\n",
                                text=True, capture_output=True, check=True, cwd=ROOT)
        assert dict(line.split("=", 1) for line in result.stdout.splitlines())[expected] == selected


def test_canary_distinguishes_repeated_paths_from_ambiguous_merges(tmp_path, monkeypatch):
    paths = ["docs/guide.md", "Cargo.lock"]
    manifest = tmp_path / "merges.json"
    first, second = "a" * 40, "b" * 40
    manifest.write_text(json.dumps([{"sha": sha, "paths": paths} for sha in (first, second)]))
    diffs = {first: paths[:1], second: paths[:1]}
    monkeypatch.setattr(psyche_lanes, "changed_files_from_git", lambda base, head: diffs[head])
    assert psyche_lanes.canary_paths(paths, manifest) == ("docs/guide.md",)
    diffs[second] = paths
    with pytest.raises(ValueError, match="Ambiguous"):
        psyche_lanes.canary_paths(paths, manifest)
