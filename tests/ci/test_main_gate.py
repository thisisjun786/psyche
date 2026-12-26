import json
import os
import subprocess
from pathlib import Path
from unittest.mock import Mock

import pytest

from scripts.ci import main_gate

REPO = "owner/project"
BASE, HEAD = "a" * 40, "b" * 40
RUNS = f"actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={BASE}&per_page=1"
DISPATCHES = f"actions/workflows/ci.yml/runs?branch=main&event=workflow_dispatch&head_sha={BASE}&per_page=100&page=1"
JOBS = "actions/runs/42/jobs?filter=latest&per_page=100&page=1"
PR = "pulls/7"
REF = "git/ref/heads/main"
EVENTS = "issues/7/events?per_page=100&page="
ACCESS = "collaborators/reviewer/permission"
COMPARE = f"compare/{BASE}...{HEAD}?per_page=1"
LABEL = {"event": "labeled", "label": {"name": "main-red-fix"}, "actor": {"login": "reviewer"}}


@pytest.fixture
def responses(tmp_path, monkeypatch):
    pr = {
        "state": "open", "base": {"ref": "main", "sha": BASE},
        "head": {"sha": HEAD, "repo": {"full_name": REPO}}, "labels": [],
    }
    path = tmp_path / "event.json"
    path.write_text(json.dumps({"number": 7, "pull_request": pr, "action": "synchronize"}))
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(path))
    monkeypatch.setenv("GITHUB_EVENT_NAME", "pull_request")
    monkeypatch.setenv("GITHUB_REPOSITORY", REPO)
    run = {
        "id": 42, "event": "push", "head_branch": "main", "head_sha": BASE,
        "status": "completed", "conclusion": "success", "run_attempt": 2,
    }
    jobs = [
        {"name": name, "status": "completed", "conclusion": "success", "run_attempt": attempt}
        for name, attempt in [("Checks", 1), ("Rust", 2), ("Toolbox", 1)]
    ]
    data = {
        RUNS: {"workflow_runs": [run]}, JOBS: {"jobs": jobs},
        PR: pr, REF: {"object": {"sha": BASE}},
    }

    def get(endpoint):
        assert endpoint.startswith(f"repos/{REPO}/")
        key = endpoint.removeprefix(f"repos/{REPO}/")
        assert key in data, key
        return data[key]

    monkeypatch.setattr(main_gate, "_gh", get)
    return data


def label_event(action="labeled", name="main-red-fix"):
    path = Path(os.environ["GITHUB_EVENT_PATH"])
    event = json.loads(path.read_text())
    event.update(action=action, label={"name": name}, sender=LABEL["actor"])
    path.write_text(json.dumps(event))


@pytest.fixture
def repair(responses):
    responses[RUNS]["workflow_runs"][0]["conclusion"] = "failure"
    responses[JOBS]["jobs"][1]["conclusion"] = "failure"
    label_event()
    responses[PR]["labels"] = [LABEL["label"]]
    responses[EVENTS + "1"] = [LABEL]
    responses[ACCESS] = {"permission": "write"}
    responses[COMPARE] = {"merge_base_commit": {"sha": BASE}}
    return responses


def test_latest_jobs_include_successes_from_before_rust_retry(responses):
    assert main_gate.main() == 0


@pytest.fixture
def dispatch(responses, monkeypatch):
    run = responses[RUNS]["workflow_runs"].pop()
    run.update(event="workflow_dispatch", display_title=f"Full CI {BASE}")
    responses[DISPATCHES] = {"workflow_runs": [run]}
    verify = Mock(return_value={"Checks": "success", "Rust": "success", "Toolbox": "success"})
    monkeypatch.setattr(main_gate.revert_status, "verify", verify)
    return run, verify


def test_missing_push_accepts_verified_full_dispatch(responses, dispatch):
    run, verify = dispatch
    responses[DISPATCHES]["workflow_runs"].insert(0, dict(run, id=43, display_title="Probe"))
    assert main_gate.main() == 0
    verify.assert_called_once_with(main_gate._gh, REPO, "main", BASE, 42)


@pytest.mark.parametrize("change", [
    {"event": "push"}, {"head_branch": "other"}, {"head_sha": HEAD},
    {"display_title": f"Full CI {BASE} probe"}, {"display_title": f"Full CI {HEAD}"},
    {"status": "in_progress"}, {"conclusion": "failure"}, {"conclusion": "cancelled"},
])
def test_dispatch_must_be_exact_and_green(dispatch, change):
    run, verify = dispatch
    run.update(change)
    assert main_gate.main() == 1
    verify.assert_not_called()


def test_newer_failed_full_dispatch_blocks_older_success(responses, dispatch):
    run, verify = dispatch
    responses[DISPATCHES]["workflow_runs"].insert(0, dict(run, id=43, conclusion="failure"))
    assert main_gate.main() == 1
    verify.assert_not_called()


@pytest.mark.parametrize("result", ["unproved", "missing", "failure"])
def test_dispatch_needs_verified_jobs(dispatch, result):
    _, verify = dispatch
    if result == "unproved":
        verify.side_effect = main_gate.Unproved("Invalid dispatch")
    elif result == "missing":
        del verify.return_value["Rust"]
    else:
        verify.return_value["Rust"] = result
    assert main_gate.main() == 1
    verify.assert_called_once()


def test_dispatch_still_requires_current_main(responses, dispatch):
    responses[REF]["object"]["sha"] = HEAD
    assert main_gate.main() == 1


@pytest.mark.parametrize("change", [
    {"event": "pull_request"}, {"event": "workflow_dispatch"}, {"head_branch": "other"},
    {"head_sha": HEAD}, {"status": "in_progress"}, {"conclusion": None},
])
def test_wrong_or_unfinished_run_even_with_label(repair, change):
    repair[RUNS]["workflow_runs"][0].update(change)
    assert main_gate.main() == 1


@pytest.mark.parametrize("result", ["missing", "cancelled", "failure"])
def test_emergency_requires_authorized_label_event(repair, result):
    runs = repair[RUNS]["workflow_runs"]
    if result == "missing":
        runs.clear()
        repair[DISPATCHES] = {"workflow_runs": []}
    else:
        runs[0]["conclusion"] = result
    label_event("synchronize")
    assert main_gate.main() == 1
    label_event()
    assert main_gate.main() == 0


@pytest.mark.parametrize("change", [
    {"name": "Checks"}, {"name": "Other"}, {"conclusion": "failure"}, {"conclusion": "skipped"},
    {"conclusion": "cancelled"}, {"status": "queued", "conclusion": None},
])
def test_success_needs_all_three_jobs(responses, change):
    responses[JOBS]["jobs"][1].update(change)
    assert main_gate.main() == 1


@pytest.mark.parametrize("permission", ["write", "maintain", "admin"])
def test_repair_on_exact_base(repair, permission):
    repair[ACCESS]["permission"] = permission
    assert main_gate.main() == 0


@pytest.mark.parametrize("action,name", [("synchronize", "main-red-fix"), ("labeled", "other")])
def test_existing_label_cannot_authorize_another_event(repair, action, name):
    label_event(action, name)
    assert main_gate.main() == 1


@pytest.mark.parametrize("field", ["fork", "behind", "base", "branch", "head", "removed", "no_event", "triage"])
def test_invalid_repair(repair, field):
    pr = repair[PR]
    if field == "fork":
        pr["head"]["repo"]["full_name"] = "fork/project"
    elif field == "behind":
        repair[COMPARE]["merge_base_commit"]["sha"] = "c" * 40
    elif field == "base":
        pr["base"]["sha"] = HEAD
    elif field == "branch":
        repair[REF]["object"]["sha"] = HEAD
    elif field == "head":
        pr["head"]["sha"] = BASE
    elif field == "removed":
        pr["labels"].clear()
    elif field == "no_event":
        repair[EVENTS + "1"].clear()
    else:
        repair[ACCESS]["permission"] = "triage"
    assert main_gate.main() == 1


@pytest.mark.parametrize("action", ["unlabeled", "labeled"])
def test_latest_label_event_controls_authorization(repair, action):
    repair[EVENTS + "1"] += [{"event": "closed"}] * 99
    repair[EVENTS + "2"] = [dict(LABEL, event=action, actor={"login": "other"})]
    repair["collaborators/other/permission"] = {"permission": "read"}
    assert main_gate.main() == 1


def test_api_error_blocks(responses, monkeypatch):
    def unavailable(path):
        raise subprocess.CalledProcessError(1, ["gh", "api", path])

    monkeypatch.setattr(main_gate, "_gh", unavailable)
    assert main_gate.main() == 1
