"""Integration test with the pinned toolkit. Run explicitly so unit tests stay offline."""

import json
import os
import re
import subprocess

from ruamel.yaml import YAML

from tests.ci.test_revert_search import git, green_repo, merge  # noqa: F401
from tests.ci.test_scope_canary import JOBS, ROOT


def test_scope_canary_reports_only_missed_merges(tmp_path, green):
    calls = [job["with"] for job in JOBS.values() if "uses" in job]
    ref, = {call["design_map_ref"] for call in calls}
    assert re.fullmatch("[0-9a-f]{40}", ref)
    # The PR branches before a lockfile change lands on main. The pinned
    # collector's -m diff can include the lockfile from the second parent.
    covered, _ = merge(green, "dependencies", "Cargo.lock")
    path = "crates/loop/src/lib.rs"
    missed, _ = merge(green, "runtime", path)
    run = "https://github.com/o/r/actions/runs/42"
    merges = tmp_path / "merges.json"
    merges.write_text(json.dumps([
        {"sha": sha, "pr": number, "paths": git("diff-tree", "--no-commit-id", "--name-only",
                                                 "-r", "-m", "--first-parent", sha).splitlines()}
        for sha, number in [(missed, 17), (covered, 18)]
    ]))
    kit = tmp_path / "kit"
    subprocess.run(["git", "init", "-q", kit], check=True)
    subprocess.run(["git", "-C", kit, "fetch", "--depth=1",
                    "https://github.com/thisisjun786/design-map.git", ref], check=True)
    subprocess.run(["git", "-C", kit, "checkout", "-q", "--detach", ref], check=True)

    workflow = YAML(typ="safe").load(kit / ".github/workflows/reusable-scope-canary.yml")
    steps = workflow["jobs"]["scope-canary"]["steps"]
    analysis, = [step for step in steps if step.get("id") == "canary"]
    assert analysis["env"]["MERGES_JSON"] == "${{ steps.collect.outputs.merges_json }}"
    for call in calls:
        lane = call["failed_lane"]
        result = subprocess.run([
            "node", kit / "src/ci-kit.mjs", "scope-canary", "--failed-lane", lane,
            "--merges-json", merges, "--classifier-cmd", call["classifier_cmd"], "--run-url", run,
        ], cwd=ROOT, capture_output=True, text=True, check=True,
            env={**os.environ, "MERGES_JSON": str(merges), "GIT_DIR": str(tmp_path / ".git")})
        alert, = json.loads(result.stdout)["misses"]
        assert alert["pr"] == 17 and alert["sha"] == missed and alert["lane"] == lane
        for detail in (run, "PR #17", path, f"{lane}=false"):
            assert detail in alert["comment"]
