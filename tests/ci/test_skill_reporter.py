"""Check that the Toolbox step produces evidence the revert probe can identify."""

import json
import re
import subprocess
from pathlib import Path

from ruamel.yaml import YAML

from scripts.ci import revert_probe


def test_skill_failure_has_signature(tmp_path, monkeypatch):
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml"
    steps = YAML(typ="safe").load(workflow)["jobs"]["toolbox"]["steps"]
    step = next(s for s in steps if s.get("name") == "Tests of the skills")
    test = tmp_path / "toolbox/skills/example/scripts/example.test.mjs"
    test.parent.mkdir(parents=True)
    test.write_text(
        "import test from 'node:test';\n"
        "test('skill failure', () => { throw new Error('intentional failure'); });\n"
    )
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    subprocess.run(["git", "add", str(test)], cwd=tmp_path, check=True)
    result = subprocess.run(
        ["bash", "-e", "-c", step["run"]], cwd=tmp_path,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    assert result.returncode != 0
    assert "intentional failure" in result.stdout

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
    assert re.fullmatch("[a-f0-9]{64}", revert_probe.signature("o/r", 17, 1, "toolbox"))
