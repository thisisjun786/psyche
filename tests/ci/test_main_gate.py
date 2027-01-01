import json
import os
import subprocess
from pathlib import Path
from unittest.mock import Mock

import pytest

from scripts.ci import main_gate

REPO = "owner/project"
BASE, HEAD = "a" * 40, "b" * 40
PUSHES = "actions/workflows/ci.yml/runs?branch=main&event=push&per_page=100"
RUNS = "actions/workflows/ci.yml/runs?branch=main&event=push&status=completed&per_page=100&page=1"
DISPATCHES = ("actions/workflows/ci.yml/runs?branch=main&event=workflow_dispatch&status=completed"
              "&actor=github-actions%5Bbot%5D&per_page=100&page=1")
DEVICE = "actions/workflows/auto-revert.yml/runs?event=workflow_run&per_page=100"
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
        for name, attempt in [("Checks", 1), ("Rust", 2), ("PostgreSQL seat", 1), ("Toolbox", 1)]
    ]
    data = {
        PUSHES: {"workflow_runs": []},
        RUNS: {"workflow_runs": [run]}, DISPATCHES: {"workflow_runs": []}, JOBS: {"jobs": jobs},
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


def test_main_moved_during_check(responses):
    responses[PR]["base"]["sha"] = responses[REF]["object"]["sha"] = "c" * 40
    assert main_gate.main() == 0


@pytest.mark.parametrize("completed", ["success", "failure"])
def test_running_main_uses_last_completed_result(responses, completed, capsys):
    runs = responses[RUNS]["workflow_runs"]
    runs[0]["conclusion"] = completed
    runs.insert(0, dict(runs[0], id=43, head_sha="c" * 40, status="in_progress", conclusion=None))
    assert main_gate.main() == (0 if completed == "success" else 1)
    if completed == "failure":
        assert f"Main CI at {BASE} (failure)" in capsys.readouterr().err


def test_newer_red_push_beats_older_green(responses, capsys):
    runs = responses[RUNS]["workflow_runs"]
    red = "c" * 40
    runs.insert(0, dict(runs[0], id=43, head_sha=red, conclusion="failure"))
    assert main_gate.main() == 1
    assert f"Main CI at {red} (failure)" in capsys.readouterr().err


@pytest.mark.parametrize("device,expected", [
    ([("Failed main CI 43", "in_progress")], 0),
    ([("Failed main CI 43", "queued")], 0),
    # The device stopped, or never started, without asking for a retry.
    ([("Failed main CI 43", "completed")], 1),
    ([("Failed main CI 41", "in_progress")], 1),
    ([], 1),
])
def test_first_failure_is_provisional_only_while_the_device_works(responses, device, expected, capsys):
    runs = responses[RUNS]["workflow_runs"]
    red = "c" * 40
    runs.insert(0, dict(runs[0], id=43, head_sha=red, conclusion="failure", run_attempt=1))
    responses[DEVICE] = {"workflow_runs": [{"display_title": title, "status": status} for title, status in device]}
    assert main_gate.main() == expected
    if expected:
        assert f"Main CI at {red} (failure)" in capsys.readouterr().err


@pytest.fixture
def dispatch(responses, monkeypatch):
    run = responses[RUNS]["workflow_runs"].pop()
    run.update(event="workflow_dispatch", display_title=f"Full CI {BASE}")
    responses[DISPATCHES] = {"workflow_runs": [run]}
    verify = Mock(return_value={
        "Checks": "success", "Rust": "success", "PostgreSQL seat": "success", "Toolbox": "success",
    })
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
    if change == {"conclusion": "failure"}:
        verify.assert_called_once()
    else:
        verify.assert_not_called()


def test_newer_failed_full_dispatch_blocks_older_success(responses, dispatch):
    run, verify = dispatch
    responses[DISPATCHES]["workflow_runs"].insert(0, dict(run, id=43, conclusion="failure"))
    assert main_gate.main() == 1
    verify.assert_called_once_with(main_gate._gh, REPO, "main", BASE, 43)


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


def test_completed_dispatch_survives_main_advancing(responses, dispatch):
    responses[REF]["object"]["sha"] = HEAD
    responses[PR]["base"]["sha"] = HEAD
    assert main_gate.main() == 0


@pytest.mark.parametrize("order,push,full,expected", [
    ("ahead", "failure", "success", 0), ("ahead", "success", "failure", 1),
    ("behind", "failure", "success", 1), ("behind", "success", "failure", 0),
    ("diverged", "success", "success", 1),
])
def test_commit_order_decides_across_sources(responses, dispatch, order, push, full, expected):
    run, verify = dispatch
    responses[RUNS]["workflow_runs"] = [dict(run, event="push", conclusion=push)]
    run.update(id=43, head_sha=HEAD, display_title=f"Full CI {HEAD}", conclusion=full)
    verify.return_value["Rust"] = full
    responses[COMPARE] = {"status": order}
    assert main_gate.main() == expected
    if order == "ahead":
        verify.assert_called_once_with(main_gate._gh, REPO, "main", HEAD, 43)
    else:
        verify.assert_not_called()


def test_probes_cannot_hide_a_failed_dispatch(responses, dispatch):
    run, verify = dispatch
    run.update(conclusion="failure")
    verify.return_value["Checks"] = "failure"
    responses[DISPATCHES[:-1] + "2"] = responses[DISPATCHES]
    responses[DISPATCHES] = {"workflow_runs": [dict(run, display_title="Probe")] * 100}
    assert main_gate.main() == 1
    verify.assert_called_once_with(main_gate._gh, REPO, "main", BASE, 42)


@pytest.mark.parametrize("field", ["closed", "retargeted", "head"])
def test_green_main_does_not_authorize_a_changed_pr(responses, field):
    pr = responses[PR]
    if field == "closed":
        pr["state"] = "closed"
    elif field == "retargeted":
        pr["base"]["ref"] = "other"
    else:
        pr["head"]["sha"] = BASE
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
    assert main_gate.main() == (1 if result == "missing" else 0)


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


@pytest.mark.parametrize("result", ["success", "failure", "cancelled"])
@pytest.mark.parametrize("status", ["queued", "waiting", "pending", "requested", "in_progress"])
def test_cancelled_push_waits_for_a_newer_push_and_rechecks_it(responses, monkeypatch, result, status):
    runs = responses[RUNS]["workflow_runs"]
    newer = dict(runs[0], run_number=42, status=status, conclusion=None)
    runs[0].update(id=41, run_number=41, head_sha="c" * 40, conclusion="cancelled")
    responses[f"compare/{'c' * 40}...{BASE}?per_page=1"] = {"status": "ahead"}
    responses[PUSHES] = {"workflow_runs": [newer]}
    waits = []

    def finish(seconds):
        waits.append(seconds)
        responses[PUSHES]["workflow_runs"].clear()
        runs.insert(0, dict(newer, status="completed", conclusion=result))

    monkeypatch.setattr("time.sleep", finish)
    assert main_gate.main() == (0 if result == "success" else 1)
    assert len(waits) == 1


def test_older_queue_and_finished_pushes_do_not_delay_a_cancellation(responses, monkeypatch):
    run = responses[RUNS]["workflow_runs"][0]
    run.update(conclusion="cancelled", run_number=42)
    responses[PUSHES]["workflow_runs"] = [
        dict(run, run_number=43), run, dict(run, run_number=41, status="queued", conclusion=None),
    ]
    monkeypatch.setattr("time.sleep", lambda _: pytest.fail("No newer push is pending"))
    assert main_gate.main() == 1


def test_a_stalled_replacement_never_turns_a_cancellation_green(responses, monkeypatch):
    run = responses[RUNS]["workflow_runs"][0]
    run.update(conclusion="cancelled", run_number=42)
    responses[PUSHES] = {"workflow_runs": [dict(run, id=43, run_number=43, status="in_progress", conclusion=None)]}
    waits = []
    monkeypatch.setattr("time.sleep", waits.append)
    assert main_gate.main() == 1
    assert 0 < sum(waits) <= 360


def test_a_rerun_hiding_the_cancellation_cannot_reuse_an_older_green(responses, monkeypatch):
    runs = responses[RUNS]["workflow_runs"]
    runs.insert(0, dict(runs[0], id=43, run_number=43, head_sha=HEAD, conclusion="cancelled"))
    responses[PUSHES] = {"workflow_runs": [dict(runs[0], id=44, run_number=44, status="in_progress")]}
    responses[f"compare/{HEAD}...{BASE}?per_page=1"] = {"status": "behind"}
    monkeypatch.setattr("time.sleep", lambda _: runs.pop(0))
    assert main_gate.main() == 1
