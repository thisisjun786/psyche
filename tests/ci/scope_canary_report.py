"""Replay the full canary against a local merge graph and recorded API calls."""

from ruamel.yaml import YAML

from scripts.ci import scope_canary
from tests.ci.test_revert_search import green_repo, merge  # noqa: F401
from tests.ci.test_scope_canary import JOBS, WORKFLOWS


def test_scope_canary_reports_only_missed_merges(green):
    covered, _ = merge(green, "dependencies", "Cargo.lock")
    path = "crates/loop/src/lib.rs"
    missed, _ = merge(green, "runtime", path)
    run = "https://github.com/o/r/actions/runs/42"
    comments = []

    def api(endpoint, method="GET", body=None):
        if "/workflows/" in endpoint:
            assert "branch=main" in endpoint
            # A checks-only dispatch at the failed SHA would hide the entire range.
            runs = [
                {"run_number": 11, "head_sha": missed, "event": "push"},
                {"run_number": 9, "head_sha": missed, "event": "workflow_dispatch"},
                {"run_number": 8, "head_sha": green, "event": "push"},
            ]
            if "event=push" in endpoint:
                runs = [run for run in runs if run["event"] == "push"]
            return {"workflow_runs": runs}
        if "/commits/" in endpoint:
            return [{"number": 17 if missed in endpoint else 18}]
        assert "/issues/17/comments" in endpoint
        if method == "POST":
            comments.append(body)
        return comments

    workflow = YAML(typ="safe").load(WORKFLOWS / "report-scope-canary.yml")
    job = workflow["jobs"]["scope-canary"]
    assert job["name"] == "Scope Canary"
    assert job["steps"][-1]["run"] == "python3 -m scripts.ci.scope_canary"
    event = {"workflow_id": 1, "head_sha": missed, "run_number": 10, "html_url": run}
    for job in JOBS.values():
        if "uses" not in job:
            continue
        lane = job["with"]["failed_lane"]
        for _ in range(2):
            report = scope_canary.report(api, "o/r", event, lane)
            for detail in (run, "PR #17", path, f"{lane}=false", f"design-map-scope-canary:{missed}:{lane}"):
                assert detail in report
            assert "Cargo.lock" not in report
    assert len(comments) == 3
