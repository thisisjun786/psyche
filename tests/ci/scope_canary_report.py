"""Replay the full canary against a local merge graph and recorded API calls."""

from urllib.parse import parse_qs, urlsplit

from ruamel.yaml import YAML

from scripts.ci import scope_canary
from tests.ci.test_revert_search import git, green_repo, merge  # noqa: F401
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
    event = {"workflow_id": 1, "created_at": "2026-01-02T03:04:05Z", "head_sha": missed, "run_number": 10, "html_url": run}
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


def test_previous_green_can_be_beyond_the_first_page(green):
    first, _ = merge(green, "first")
    failed, _ = merge(first, "second")
    run = {"workflow_id": 1, "created_at": "2026-01-02T03:04:05Z", "head_sha": failed, "run_number": 10}

    def api(endpoint):
        query = parse_qs(urlsplit(endpoint).query)
        assert query["created"] == ["<=" + run["created_at"]]
        page = int(query.get("page", ["1"])[0])
        if page == 1:
            return {"workflow_runs": [{"run_number": 110 - i, "head_sha": failed}
                                      for i in range(int(query["per_page"][0]))]}
        assert page == 2
        return {"workflow_runs": [{"run_number": 9, "head_sha": green}]}

    assert scope_canary.commits(api, "o/r", run) == [failed, first]


def test_full_red_range_includes_the_oldest_missed_merge(green):
    first, _ = merge(green, "first")
    for _ in range(50):
        git("commit", "--allow-empty", "-qm", "later")
    failed = git("rev-parse", "HEAD")
    run = {"workflow_id": 1, "created_at": "2026-01-02T03:04:05Z", "head_sha": failed, "run_number": 52}

    def api(endpoint):
        return {"workflow_runs": [{"run_number": 1, "head_sha": green}]}

    revisions = scope_canary.commits(api, "o/r", run)
    assert len(revisions) == 51
    assert revisions[-1] == first
