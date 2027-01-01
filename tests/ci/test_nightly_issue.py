"""scripts/ci/nightly_issue.py: one issue stays open while the trunk's nightly run is red, and the next green run closes it."""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import nightly_issue
from scripts.ci.nightly_issue import report
from tests.ci._gha_expr import condition


class Repo:
    def __init__(self):
        self.runs: dict[int, dict] = {}
        self.issues: list[dict] = []
        self.comments: list[tuple[int, str]] = []

    def run(self, run_id, conclusion, failed=(), event="schedule", workflow="CI", branch="main"):
        self.runs[run_id] = {"id": run_id, "name": workflow, "event": event, "conclusion": conclusion, "run_attempt": 1,
                             "head_branch": branch,
                             "head_sha": "abcdef1234", "html_url": f"https://ci/{run_id}",
                             "jobs": [{"name": n, "conclusion": "failure"} for n in failed] + [{"name": "Lint", "conclusion": "success"}]}

    def __call__(self, path, method="GET", body=None):
        route = path.split("?")[0]
        if "page=2" in path:
            return {"jobs": []} if route.endswith("/jobs") else []
        if method == "POST" and route.endswith("/issues"):
            issue = {**body, "number": 500 + len(self.issues), "state": "open"}
            self.issues.append(issue)
            return issue
        if method == "POST":
            self.comments.append((int(route.split("/")[-2]), body["body"]))
            return body
        if method == "PATCH":
            next(i for i in self.issues if i["number"] == int(route.split("/")[-1]))["state"] = body["state"]
            return None
        if route.endswith("/milestones"):
            return [{"title": "Upkeep (rolling)", "number": 9}]
        if route.endswith("/issues"):
            return [i for i in self.issues if i["state"] == "open"]
        if route.endswith("/jobs"):
            return {"jobs": self.runs[int(route.split("/")[-4])]["jobs"]}
        return self.runs[int(route.split("/")[-1])]


@pytest.mark.parametrize(("changes", "reports"), [
    ({}, True), ({"run_attempt": 2}, True), ({"conclusion": "success"}, True),
    ({"path": ".github/workflows/ci.yml"}, False), ({"event": "push"}, False),
    ({"event": "workflow_dispatch"}, False), ({"head_branch": "dev"}, False),
    ({"conclusion": "timed_out"}, True), ({"conclusion": "cancelled"}, False), ({"conclusion": "skipped"}, False),
])
def test_report_follows_the_scheduled_loop_explorer(changes, reports):
    workflows = Path(__file__).resolve().parents[2] / ".github/workflows"
    explorer = YAML(typ="safe").load((workflows / "loop-explorer.yml").read_text())
    workflow = YAML(typ="safe").load((workflows / "nightly-ci.yml").read_text())
    assert explorer["on"]["schedule"]
    trigger = workflow["on"]["workflow_run"]
    assert trigger["workflows"] == [explorer["name"]] and trigger["types"] == ["completed"]
    run = {"event": "schedule", "path": ".github/workflows/loop-explorer.yml", "head_branch": "main",
           "conclusion": "failure", "run_attempt": 1, **changes}
    ctx = {"github": {"event": {"workflow_run": run, "repository": {"default_branch": "main"}}}}
    assert condition(workflow["jobs"]["report"]["if"], ctx) is reports


@pytest.mark.parametrize("conclusion", ["timed_out", "failure"])
def test_a_timed_out_exploration_names_the_cancelled_job(conclusion):
    repo = Repo()
    repo.run(1, conclusion, workflow="Nightly loop explorer")
    repo.runs[1]["jobs"] = [{"name": "explore", "conclusion": "cancelled"}]
    assert report(repo, "o/r", 1) == "opened #500"
    assert "Failed: `explore`" in repo.issues[0]["body"]


def test_cancelled_exploration_leaves_the_open_issue_alone():
    repo = Repo()
    repo.run(1, "failure", failed=["explore"], workflow="Nightly loop explorer")
    assert report(repo, "o/r", 1) == "opened #500"
    assert repo.issues[0]["title"] == "CI: the nightly loop explorer run on main is red"
    repo.run(2, "cancelled", workflow="Nightly loop explorer")
    assert report(repo, "o/r", 2) == "no failure or recovery"
    assert repo.issues[0]["state"] == "open" and not repo.comments


def test_red_nights_keep_one_issue_and_a_green_night_closes_it():
    repo = Repo()
    repo.run(1, "failure", failed=["Rust tests (macOS)"])
    assert report(repo, "o/r", 1) == "opened #500"
    [issue] = repo.issues
    assert issue["title"] == "CI: the nightly CI run on main is red" and issue["milestone"] == 9 and "`Rust tests (macOS)`" in issue["body"]
    repo.run(2, "failure", failed=["Engine add-on and binary (darwin-arm64)"])
    assert report(repo, "o/r", 2) == "commented on #500"
    assert len(repo.issues) == 1
    repo.run(3, "success")
    assert report(repo, "o/r", 3) == "closed #500"
    assert repo.issues[0]["state"] == "closed"
    repo.run(4, "success")
    assert report(repo, "o/r", 4) == "green, no issue open"


def test_a_run_that_is_not_nightly_changes_nothing():
    repo = Repo()
    repo.run(1, "failure", failed=["Lint"], event="push")
    assert report(repo, "o/r", 1) == "not a nightly run"
    assert repo.issues == [] and repo.comments == []


def test_a_green_night_of_one_workflow_leaves_the_other_workflows_issue_open():
    repo = Repo()
    repo.run(1, "failure", failed=["Engine (macos-arm64)"], workflow="Release")
    assert report(repo, "o/r", 1) == "opened #500"
    repo.run(2, "success", workflow="CI")
    assert report(repo, "o/r", 2) == "green, no issue open"
    assert repo.issues[0]["state"] == "open" and repo.issues[0]["title"] == "CI: the nightly Release run on main is red"
    repo.run(3, "success", workflow="Release")
    assert report(repo, "o/r", 3) == "closed #500"


def test_an_issue_opened_before_the_rename_stays_the_one_issue_until_main_is_green():
    repo = Repo()
    repo.run(1, "failure", failed=["Lint"], branch="dev")
    assert report(repo, "o/r", 1) == "opened #500"
    assert repo.issues[0]["title"] == "CI: the nightly CI run on dev is red"
    repo.run(2, "failure", failed=["Lint"])
    assert report(repo, "o/r", 2) == "commented on #500"
    assert len(repo.issues) == 1
    repo.run(3, "success")
    assert report(repo, "o/r", 3) == "closed #500"


@pytest.mark.parametrize("method,error,asked", [
    ("GET", subprocess.CalledProcessError(1, "gh"), 3), ("POST", subprocess.CalledProcessError(1, "gh"), 1),
    # A request that used its whole minute is not repeated: some jobs that read have five minutes in all.
    ("GET", subprocess.TimeoutExpired("gh", 60), 1),
])
def test_only_a_quick_read_is_asked_for_again(monkeypatch, method, error, asked):
    calls = []

    def gh(command, **kwargs):
        calls.append(command)
        raise error

    monkeypatch.setattr(nightly_issue.subprocess, "run", gh)
    monkeypatch.setattr(nightly_issue.time, "sleep", lambda seconds: None)
    with pytest.raises(type(error)):
        nightly_issue._gh("repos/o/r", method=method)
    assert len(calls) == asked


@pytest.mark.parametrize("bad", ["<html>Bad gateway</html>", "", "\n"])
def test_a_read_returns_the_first_good_answer(monkeypatch, bad):
    answers = iter([bad, json.dumps({"id": 1})])
    monkeypatch.setattr(nightly_issue.subprocess, "run",
                        lambda command, **kwargs: subprocess.CompletedProcess(command, 0, stdout=next(answers)))
    monkeypatch.setattr(nightly_issue.time, "sleep", lambda seconds: None)
    assert nightly_issue._gh("repos/o/r") == {"id": 1}
