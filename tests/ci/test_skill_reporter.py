"""Check that the Toolbox step produces evidence the revert probe can identify."""

import json
import re
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import revert_probe


@pytest.mark.parametrize("case", ["single", "multiple", "group", "two failures"])
def test_skill_failure_has_signature(tmp_path, monkeypatch, case):
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml"
    steps = YAML(typ="safe").load(workflow)["jobs"]["toolbox"]["steps"]
    step = next(s for s in steps if s.get("name") == "Tests of the skills")
    test = tmp_path / "crates/packs/psys-pack-coding/skills/example/scripts/example.test.mjs"
    test.parent.mkdir(parents=True)
    failure = "test('skill failure', () => { throw new Error('intentional failure'); });"
    if case != "single":
        test.with_name("a.test.mjs").write_text("import test from 'node:test'; test('good', () => {});\n")
    if case in ("group", "two failures"):
        if case == "two failures":
            failure += "\n" + failure.replace("skill failure", "other failure")
        failure = f"describe('group', () => {{\n{failure}\n}});"
    test.write_text("import test, { describe } from 'node:test';\n" + failure + "\n")
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    subprocess.run(["git", "add", str(test.parent)], cwd=tmp_path, check=True)
    result = subprocess.run(
        ["bash", "-e", "-c", step["run"]], cwd=tmp_path,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    assert result.returncode != 0
    assert "intentional failure" in result.stdout
    if case != "single":
        assert "ok 1 - good" in result.stdout

    job = {
        "id": 31, "run_id": 17, "run_attempt": 1, "name": "Toolbox",
        "status": "completed", "conclusion": "failure",
        "steps": [{"name": step["name"], "conclusion": "failure"}],
    }
    responses = {
        "repos/o/r/actions/runs/17/attempts/1/jobs?per_page=100": json.dumps({"jobs": [job], "total_count": 1}),
        "repos/o/r/actions/jobs/31/logs": result.stdout,
    }
    monkeypatch.setattr(revert_probe, "_gh", lambda path, body=None: responses[path])
    monkeypatch.setattr(revert_probe, "_job_log",
                        lambda repo: lambda job_id: responses[f"repos/{repo}/actions/jobs/{job_id}/logs"], raising=False)
    if case == "two failures":
        assert "other failure" in result.stdout
        with pytest.raises(revert_probe.Unproved):
            revert_probe.signature("o/r", 17, 1, "toolbox")
        return
    signature = revert_probe.signature("o/r", 17, 1, "toolbox")
    assert re.fullmatch("[a-f0-9]{64}", signature)
    if case == "group":
        log = "repos/o/r/actions/jobs/31/logs"
        responses[log] = result.stdout.replace("group", "outer")
        assert revert_probe.signature("o/r", 17, 1, "toolbox") == signature
        responses[log] = result.stdout.replace("skill failure", "other failure")
        assert revert_probe.signature("o/r", 17, 1, "toolbox") != signature
