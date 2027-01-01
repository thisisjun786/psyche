"""Run the retry, search and handoff against real merges and a recording API."""

import json
import os
import subprocess
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

import pytest
from ruamel.yaml import YAML

from scripts.ci import device, revert_run
from tests.ci import _gha_expr as gha
from tests.ci.test_revert_probe import ERROR, LIBTEST, NEXTEST, POSTGRES_STEP
from tests.ci.test_revert_search import git, green_repo, merge  # noqa: F401

WORKFLOWS = Path(__file__).resolve().parents[2] / ".github/workflows"


class Actions:
    def __init__(self, base, tip):
        self.run = {"head_sha": tip, "head_branch": "main", "event": "push", "id": 19,
                    "html_url": "https://example.org/19", "run_number": 7,
                    "run_attempt": 1, "conclusion": "failure", "path": ".github/workflows/ci.yml"}
        self.previous = dict(self.run, head_sha=base, run_number=4, conclusion="success")
        self.current = self.run
        self.outcome = "failure"
        self.retries = 0
        self.closed = False
        self.comments = []
        self.jobs = {i: [{"name": "Checks", "conclusion": "failure"}] for i in (1, 2)}

    def __call__(self, path, method="GET", body=None):
        route = path.removeprefix("repos/o/r/").split("?")[0]
        if route == "issues/9":
            if method == "PATCH":
                assert body["state"] == "closed"
                self.closed = True
            return {"state": "closed" if self.closed else "open"}
        if method == "POST":
            if route == "issues":
                return {"number": 9}
            if route == "issues/9/comments":
                self.comments.append(body["body"])
                return
            assert route == "actions/runs/19/rerun-failed-jobs"
            self.retries += 1
            self.current = dict(self.run, run_attempt=2, status="completed", conclusion=self.outcome)
            return
        if route.endswith("/jobs"):
            jobs = self.jobs[int(route.split("/")[-2])]
            return {"jobs": jobs, "total_count": len(jobs)}
        if route == "actions/runs/19":
            return self.current
        if route == "git/ref/heads/main":
            return {"object": {"sha": self.run["head_sha"]}}
        assert route == "actions/workflows/ci.yml/runs"
        return {"workflow_runs": [dict(self.previous, run_number=8), self.previous]}


@pytest.mark.parametrize("case", ["bad-first", "bad-second", "once", "migration", "changed", "unstable"])
def test_retry_to_output(green, tmp_path, monkeypatch, case):
    first = merge(green, "one", "migrations/001.sql" if case == "migration" else "one")[0]
    tip = merge(green, "two")[0]
    culprit = tip if case == "bad-second" else first
    api = Actions(green, tip)
    if case == "once":
        api.outcome = "success"
    output = tmp_path / "result"
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))
    monkeypatch.setattr(revert_run.time, "sleep", lambda _: None)
    monkeypatch.setattr(device.revert_probe, "signature",
                        lambda repo, run, attempt, job: "other" if case == "changed" and attempt == 2 else "bad")
    seen = []

    def probe(repo, branch, sha, job):
        assert (repo, branch, job) == ("o/r", "main", "checks")
        seen.append(sha)
        if case == "unstable" and seen.count(culprit) == 2:
            return ""
        return "bad" if git("show", f"{sha}:" + ("two" if culprit == tip else
                        "migrations/001.sql" if case == "migration" else "one")) else ""

    def check(*args):
        try:
            return probe(*args)
        except subprocess.CalledProcessError:
            return ""

    monkeypatch.setattr(device.revert_probe, "probe", check)
    device.handle(api, "o/r", api.run, "investigate")
    assert api.retries == 1
    assert api.closed == (case == "once")
    if api.closed:
        assert tip in api.comments[-1] and f"{api.run['html_url']}/attempts/2" in api.comments[-1]
    if case.startswith("bad-"):
        assert output.read_text().splitlines() == ["issue=9", f"culprit={culprit}"]
        assert seen.count(culprit) == 2
    else:
        assert not output.exists()
        message = {"once": "flaky", "changed": "Different", "migration": "migration", "unstable": "repeat"}
        assert message[case] in api.comments[-1]
        if case in ("once", "changed"):
            assert not seen


@pytest.mark.parametrize("lane_id,gate_id,step,log", [
    ("checks", None, "Tests of the scripts", "FAILED tests/ci/test_example.py::test_goal - AssertionError"),
    ("toolbox", None, "Tests of the skills", "not ok 9 - goal\n  ---\n  duration_ms: 42\n  location: 'test.mjs:9:1'"),
    ("rust-workspace", "rust", "Test workspace", NEXTEST),
    ("rust-workspace:4", "rust", "Test workspace", NEXTEST),
    ("rust-workspace", "rust", "Test workspace", ERROR),
    ("rust-kits-icarus", "rust", "Test Icarus kit", NEXTEST),
    ("rust-kits-storage", "rust", "Test seat kit", NEXTEST),
    ("postgres-seat-run", "postgres-seat", POSTGRES_STEP, LIBTEST),
    ("postgres-update-run", "postgres-seat", "Start, kill and stop the managed server",
     "     Running tests/server.rs (target/update/build/debug/build/psys-storage/abc123/out/server-abc123)\n"
     "test server::restore ... FAILED"),
    ("postgres-seat-run", "postgres-seat", "Rehearse storage recovery and local Git restoration",
     "     Running tests/recovery.rs (target/debug/build/psys-storage/abc123/out/recovery-abc123)\n"
     "test forge::restore ... FAILED"),
    ("postgres-seat-run:2", "postgres-seat", "Verify live withdrawal and recovery of a pre-withdrawal snapshot",
     "     Running tests/safety.rs (target/debug/deps/safety-abc123)\n"
     "test old_snapshot_cannot_revive_a_withdrawn_message ... FAILED"),
], ids=["checks", "toolbox", "workspace", "partition", "shared-build", "icarus", "storage", "postgres", "update", "recovery", "withdrawal"])
@pytest.mark.parametrize("changed", [False, True], ids=["repeated", "different"])
def test_retry_requires_the_same_failure(green, tmp_path, monkeypatch, lane_id, gate_id, step, log, changed):
    workflow = YAML(typ="safe").load(WORKFLOWS / "ci.yml")["jobs"]
    lane_id, _, shard = lane_id.partition(":")
    lane = workflow[lane_id]
    shards = lane.get("strategy", {}).get("matrix", {}).get("shard", [1])
    if gate_id:
        assert lane_id in workflow[gate_id]["needs"]
    assert step in {s.get("name") for s in lane["steps"]}
    tip, side = merge(green, "broken")
    api = Actions(green, tip)
    output = tmp_path / "result"
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))
    monkeypatch.setattr(revert_run.time, "sleep", lambda _: None)
    logs = {}
    targets = []

    def jobs(run, attempt, target):
        result = "success" if target == green else "failure"
        row = {"id": run * 100 + attempt * 10, "run_id": run, "run_attempt": attempt, "head_sha": tip,
               "status": "completed", "conclusion": result}
        failure = log
        if changed and attempt == 2:
            failure = log.replace("goal", "other").replace("restore", "other").replace("old_snapshot", "other")
        logs[row["id"]] = f"[command]/usr/bin/git log -1 --format=%H\n{target}\n" + (failure if result == "failure" else "")
        event = "push" if run == 19 else "workflow_dispatch"
        ctx = {"github": {"event_name": event}, "matrix": {"shard": int(shard or 1)},
               "needs": {"changes": {"outputs": {"toolbox": "true"}}},
               "strategy": {"job-total": len(shards)}}
        assert any(s.get("name") == step and gha.condition(s.get("if"), ctx) for s in lane["steps"])
        lane_name = gha.render(lane["name"], ctx)
        rows = [dict(row, name=lane_name, steps=[{"name": step, "conclusion": result}])]
        if log == ERROR:
            for n in shards[1:]:
                sibling = {**ctx, "matrix": {"shard": n}}
                name = gha.render(lane["name"], sibling)
                failed_step = "Lint workspace" if n == 2 else step
                rows.append(dict(row, name=name, id=row["id"] + n,
                                 steps=[{"name": failed_step, "conclusion": result}]))
                logs[row["id"] + n] = logs[row["id"]]
        if gate_id:
            rows.append(dict(row, name=workflow[gate_id]["name"], id=row["id"] + 5))
        return rows

    api.jobs = {i: jobs(19, i, tip) for i in (1, 2)}

    def request(path, body=None):
        if path == "repos/o/r":
            return {"default_branch": "main"}
        if path.endswith("/git/ref/heads/main"):
            return {"object": {"type": "commit", "sha": tip}}
        if "/runs/19/" in path:
            return api(path)
        if path.endswith("/dispatches"):
            assert body["inputs"]["only"] == ("rust" if gate_id else lane_id)
            targets.append(body["inputs"]["target"])
            return {"workflow_run_id": 20}
        if path.endswith("/runs/20"):
            return dict(api.run, id=20, event="workflow_dispatch", status="completed",
                        conclusion="success" if targets[-1] == green else "failure")
        assert "/runs/20/attempts/1/jobs?" in path
        rows = jobs(20, 1, targets[-1])
        return {"jobs": rows, "total_count": len(rows)}

    monkeypatch.setattr(device.revert_probe, "_api", request)
    monkeypatch.setattr(device.revert_probe, "_job_log", lambda repo: logs.__getitem__)
    device.handle(api, "o/r", api.run, "investigate")
    assert api.retries == 1
    if changed:
        assert not output.exists() and not targets
        assert "Different failures" in api.comments[-1]
        return
    assert output.exists(), api.comments
    assert output.read_text().splitlines() == ["issue=9", f"culprit={tip}"]
    assert green in targets and targets.count(tip) == 2 and side in targets


@pytest.mark.parametrize("retry,eligible", [
    (["Rust workspace"], True),
    (["Rust"], False),
    (["Rust kits (storage)", "Rust"], False),
    (["Rust workspace", "Rust", "Changes"], False),
])
def test_retry_compares_execution_lanes(monkeypatch, retry, eligible):
    api = Actions("a" * 40, "b" * 40)
    for attempt, names in [(1, ["Rust workspace", "Rust"]), (2, retry)]:
        api.jobs[attempt] = [{"name": name, "conclusion": "failure"} for name in names]
    monkeypatch.setattr(revert_run.time, "sleep", lambda _: None)
    assert (revert_run.retry_once(api, "o/r", api.run) is None) is eligible


@pytest.mark.parametrize("failed", [
    ["Rust"], ["PostgreSQL seat"], ["Changes"], ["Changes", "Rust", "PostgreSQL seat"],
    ["Rust workspace", "Rust kits (storage)", "Rust"], ["Rust workspace", "PostgreSQL seat"],
    ["Rust workspace", "Rust", "Unknown"],
])
def test_summary_infrastructure_or_ambiguous_failures_do_not_revert(tmp_path, monkeypatch, failed):
    api = Actions("a" * 40, "b" * 40)
    api.jobs = {i: [{"name": name, "conclusion": "failure"} for name in failed] for i in (1, 2)}
    output = tmp_path / "result"
    monkeypatch.setenv("GITHUB_OUTPUT", str(output))
    monkeypatch.setattr(revert_run.time, "sleep", lambda _: None)
    monkeypatch.setattr(device.revert_probe, "signature", lambda *args: pytest.fail("No unique execution lane"))
    device.handle(api, "o/r", api.run, "investigate")
    assert not output.exists()
    assert api.comments


def test_publish_refusal_reaches_issue(monkeypatch):
    api = Actions("a" * 40, "b" * 40)
    monkeypatch.setenv("ISSUE", "9")
    monkeypatch.setenv("CULPRIT", "invalid")
    device.handle(api, "o/r", api.run, "publish")
    assert "Manual investigation" in api.comments[-1]
    assert api.retries == 0


@pytest.mark.parametrize("probes, repair", [(100, True), (100, False), (1200, False)])
def test_probes_do_not_hide_a_green_base(probes, repair):
    from tests.ci.test_revert_status import Api, RUN, SHA

    api = Api()
    api.responses[RUN].update(head_branch="main", run_number=5)
    for job in api.jobs:
        job["head_branch"] = "main"
    history = Actions("a" * 40, "b" * 40)
    history.run["run_number"] = 2000
    runs = [dict(history.previous, event="workflow_dispatch", run_number=1500-i)
            for i in range(probes)]
    if repair:
        runs.append(api.responses[RUN])
    runs.append(history.previous)
    pages = []

    def request(path):
        if "/workflows/ci.yml/runs?" not in path:
            return api(path)
        query = parse_qs(urlsplit(path).query)
        page = int(query.get("page", ["1"])[0])
        pages.append(page)
        assert 1 <= page <= 10 and len(pages) <= 20
        selected = [r for r in runs if "event" not in query or r["event"] in query["event"]]
        return {"workflow_runs": selected[100 * (page - 1):100 * page]}

    expected = SHA if repair else history.previous["head_sha"]
    assert device.last_green(request, "o/r", history.run) == expected


def test_dispatch_cannot_investigate(tmp_path, monkeypatch):
    event = tmp_path / "event"
    event.write_text(json.dumps({"workflow_run": dict(Actions("a", "b").run, event="workflow_dispatch")}))
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))
    monkeypatch.setattr(device, "handle", lambda *args: pytest.fail("Unexpected investigation"))
    device.main()


def test_device_revision_precedes_the_suspect(green, tmp_path):
    script = Path("scripts/ci/device.py")
    script.parent.mkdir(parents=True)
    script.write_text("print('green')\n")
    git("add", str(script))
    git("commit", "-qm", "install device")
    green = git("rev-parse", "HEAD")
    tip, side = merge(green, "broken", "scripts/ci/device.py")
    jobs = YAML(typ="safe").load(WORKFLOWS / "auto-revert.yml")["jobs"]
    select = jobs["baseline"]["steps"][0]
    assert select["env"]["BEFORE"] == "${{ github.event.workflow_run.run_number }}"
    assert select["env"]["BRANCH"] == "${{ github.event.repository.default_branch }}"
    output = tmp_path / "output"
    env = dict(os.environ, GITHUB_OUTPUT=str(output), BEFORE="7", BRANCH="main",
               GITHUB_REPOSITORY="o/r", FAILED=tip)
    api = Actions(green, tip)
    runs = [dict(api.previous, run_number=8, head_sha=tip),
            dict(api.previous, event="workflow_dispatch", head_sha=side), api.previous]
    # Run the workflow's actual selector with the network call replaced.
    stub = 'gh() { printf "%s\\n" "$RESPONSE"; }\n'
    subprocess.run(["bash", "-eo", "pipefail", "-c", stub + select["run"]],
                   env=dict(env, RESPONSE=json.dumps({"workflow_runs": runs})), check=True)
    assert output.read_text().strip() == f"sha={green}"
    verify = jobs["investigate"]["steps"][1]
    assert verify["env"]["FAILED"] == "${{ github.event.workflow_run.head_sha }}"
    for revision in (tip, side, green):
        git("switch", "-q", "--detach", revision)
        result = subprocess.run(["bash", "-eo", "pipefail", "-c", verify["run"]], env=env)
        assert (result.returncode == 0) == (revision == green)


@pytest.mark.parametrize("issue, path", [("", "repos/o/r/issues"), ("9", "repos/o/r/issues/9/comments")])
def test_a_broken_device_still_reaches_an_issue(tmp_path, issue, path):
    jobs = YAML(typ="safe").load(WORKFLOWS / "auto-revert.yml")["jobs"]
    report = jobs["report"]
    assert set(report["needs"]) == set(jobs) - {"report", "resolve"}
    [step] = report["steps"]
    assert "uses" not in step
    sent = tmp_path / "sent"
    env = dict(os.environ, SENT=str(sent), ISSUE=issue, HEAD="a" * 40, FAILED="https://example.com/failed",
               GITHUB_REPOSITORY="o/r", GITHUB_SERVER_URL="https://example.com", GITHUB_RUN_ID="7")
    stub = 'gh() { printf "%s\\n" "$@" > "$SENT"; }\n'
    subprocess.run(["bash", "-eo", "pipefail", "-c", stub + step["run"]], cwd=tmp_path, env=env, check=True)
    call = sent.read_text()
    assert call.splitlines()[:2] == ["api", path]
    assert "https://example.com/failed" in call and "https://example.com/o/r/actions/runs/7" in call


def test_only_trusted_code_receives_write_permissions():
    loader = YAML(typ="safe")
    workflow = loader.load(WORKFLOWS / "auto-revert.yml")
    assert workflow["permissions"] == {}
    jobs = workflow["jobs"]
    resolve = jobs.pop("resolve")
    assert resolve["permissions"] == {"contents": "read", "issues": "write"}
    checkout, close = resolve["steps"]
    assert checkout["uses"].startswith("actions/checkout@")
    assert checkout["with"] == {"fetch-depth": 0, "persist-credentials": False}
    assert close["run"] == "python3 -m scripts.ci.device resolve"
    assert set(jobs) == {"baseline", "investigate", "publish", "mirror", "merge", "report"}
    baseline = jobs.pop("baseline")
    assert jobs.pop("report")["permissions"] == {"issues": "write"}
    assert baseline["permissions"] == {"actions": "read"}
    assert baseline["outputs"]["sha"] == "${{ steps.select.outputs.sha }}"
    assert len(baseline["steps"]) == 1 and baseline["steps"][0]["id"] == "select"
    for name, job in jobs.items():
        assert "baseline" in job["needs"]
        assert job["steps"][0]["uses"].startswith("actions/checkout@")
        assert job["steps"][0]["with"] == {
            "ref": "${{ needs.baseline.outputs.sha }}", "fetch-depth": 0, "persist-credentials": False,
        }
        assert "write" == job["permissions"]["issues"]
        assert (job["permissions"]["contents"] == "write") == (name in ("publish", "merge"))
        assert (job["permissions"].get("actions") == "write") == (name in ("investigate", "publish", "merge"))
        assert (job["permissions"].get("statuses") == "write") == (name == "mirror")
    ci = loader.load(WORKFLOWS / "ci.yml")
    for job in ci["jobs"].values():
        assert "write" not in job.get("permissions", ci["permissions"]).values()
        checkouts = [s for s in job["steps"] if str(s.get("uses", "")).startswith("actions/checkout@")]
        if checkouts:
            for step in checkouts:
                assert step["with"]["persist-credentials"] is False
                assert step["with"]["ref"] == "${{ inputs.target || github.sha }}"
        else:
            assert all("uses" not in s for s in job["steps"])


def run_resolution(monkeypatch, api, run):
    event = {"repository": {"default_branch": "main"}, "workflow_run": run}
    Path("event.json").write_text(json.dumps(event))
    monkeypatch.setenv("GITHUB_EVENT_PATH", "event.json")
    monkeypatch.setenv("GITHUB_REPOSITORY", "o/r")
    monkeypatch.setattr(device, "_gh", api)
    monkeypatch.setattr(device.sys, "argv", ["device", "resolve"])
    device.main()


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch"])
def test_green_trunk_closes_only_resolved_bot_failures(green, monkeypatch, event):
    tip = merge(green, "fixed")[0]
    newer = merge(tip, "newer")[0]
    run = dict(Actions(green, tip).run, conclusion="success", event=event, display_title=f"Full CI {tip}",
               created_at="2026-12-20T00:00:00Z", html_url="https://github.com/o/r/actions/runs/19")
    title = f"CI: main failed at {green[:12]}"
    issue = {"state": "open", "user": {"login": "github-actions[bot]", "id": 41898282}, "title": title,
             "created_at": "2026-12-19T00:00:00Z", "body": "[Initial failure](https://github.com/o/r/actions/runs/12/attempts/1)."}
    same = dict(issue, title=f"CI: main failed at {tip[:12]}")
    rows = [
        issue, dict(issue, title=title + " and was not repaired",
                    body=f"CI failed at {green} (https://github.com/o/r/actions/runs/13), and the job stopped."),
        same, dict(same, created_at="2026-12-21T00:00:00Z"),
        dict(issue, title=f"CI: main failed at {newer[:12]}"),
        dict(issue, title=title.replace("main", "dev")), dict(issue, title=title + " extra"),
        dict(issue, user={"login": "human", "id": 123}), dict(issue, user={"login": "github-actions[bot]", "id": 1}),
        dict(issue, pull_request={}), dict(issue, title="CI: main failed at 0123456789ab"),
        dict(issue, state="closed"),
    ]
    issues = {i: dict(row, number=i) for i, row in enumerate(rows, 1)}
    comments = {}

    def api(path, method="GET", body=None):
        route = path.removeprefix("repos/o/r/issues")
        if route.startswith("?"):
            assert parse_qs(urlsplit(path).query)["state"] == ["open"]
            return list(issues.values())
        number = int(route.split("/")[1])
        if method == "GET":
            return issues[number]
        if method == "POST":
            assert route == f"/{number}/comments" and number not in comments
            comments[number] = body["body"]
        else:
            assert method == "PATCH" and body["state"] == "closed" and number in comments
            issues[number].update(body)

    for _ in range(2):
        run_resolution(monkeypatch, api, run)
    assert set(comments) == {1, 2, 3}
    assert all(tip in text and run["html_url"] in text for text in comments.values())
    assert {i for i, row in issues.items() if row["state"] == "closed"} == {1, 2, 3, 12}


@pytest.mark.parametrize("change,allowed", [
    ({}, True), ({"event": "schedule"}, True), ({"run_attempt": 2}, True),
    ({"event": "workflow_dispatch"}, True),
    ({"event": "workflow_dispatch", "display_title": "workflow_dispatch"}, False),
    ({"event": "workflow_dispatch", "display_title": "Full CI wrong"}, False),
    ({"event": "pull_request"}, False), ({"head_branch": "dev"}, False),
    ({"path": ".github/workflows/other.yml"}, False), ({"conclusion": "cancelled"}, False),
    ({"conclusion": "failure"}, False),
])
def test_resolution_requires_green_full_trunk_ci(monkeypatch, tmp_path, change, allowed):
    monkeypatch.chdir(tmp_path)
    sha = "a" * 40
    run = dict(Actions("", sha).run, conclusion="success", display_title=f"Full CI {sha}") | change
    ctx = {"github": {"event": {"repository": {"default_branch": "main"}, "workflow_run": run}}}
    job = YAML(typ="safe").load(WORKFLOWS / "auto-revert.yml")["jobs"]["resolve"]
    assert gha.condition(job["if"], ctx) is allowed
    calls = []

    def empty(path):
        calls.append(path)
        return []

    run_resolution(monkeypatch, empty, run)
    assert len(calls) == int(allowed)


def test_green_retry_only_covers_its_own_later_alerts_on_the_same_commit(green, monkeypatch):
    run = dict(Actions("", green).run, conclusion="success", run_attempt=2, created_at="2026-12-20T00:00:00Z")
    title = f"CI: main failed at {green[:12]}"
    issue = {"user": {"login": "github-actions[bot]", "id": 41898282}, "state": "open",
             "title": title, "created_at": "2026-12-20T00:01:00Z"}
    pages = [
        [dict(issue, number=i, body="[Initial failure](https://example.org/190/attempts/1).") for i in range(1, 101)],
        [dict(issue, number=101, body="[Initial failure](https://example.org/19/attempts/1)."),
         dict(issue, number=102, title=title + " and was not repaired",
              body=f"CI failed at {green} (https://example.org/19), and the job stopped.")],
    ]
    closed = []

    def api(path, method="GET", body=None):
        if "?" in path:
            return pages[int(parse_qs(urlsplit(path).query)["page"][0]) - 1]
        if method == "GET":
            return issue
        if method == "PATCH":
            closed.append(path)

    run_resolution(monkeypatch, api, run)
    assert closed == ["repos/o/r/issues/101", "repos/o/r/issues/102"]


@pytest.mark.parametrize("retry", [True, False])
def test_repeating_an_interrupted_close_does_not_repeat_the_comment(retry):
    run = Actions("", "b" * 40).run
    comments = []
    patches = []

    def api(path, method="GET", body=None):
        if method == "POST":
            comments.append(dict(body, user={"login": "github-actions[bot]", "id": 41898282}))
        elif method == "PATCH":
            patches.append(body["state"])
            if len(patches) == 1:
                raise OSError("Interrupted before closing")
        elif "/comments?" in path:
            return comments
        else:
            return {"state": "open", "comments": len(comments)}

    with pytest.raises(OSError):
        device.close_issue(api, "repos/o/r/issues/9", run, retry=True)
    passed = dict(run, run_attempt=2, conclusion="success")
    device.close_issue(api, "repos/o/r/issues/9", passed, retry=retry)
    assert patches == ["closed", "closed"]
    assert len(comments) == 1


def test_retry_and_completion_share_one_workflow_slot_per_ci_run():
    workflow = YAML(typ="safe").load(WORKFLOWS / "auto-revert.yml")

    def group(run_id, attempt, result):
        run = {"id": run_id, "run_attempt": attempt, "conclusion": result}
        return gha.render(workflow["concurrency"], {"github": {"event": {"workflow_run": run}}})

    assert group(19, 1, "failure") == group(19, 2, "success")
    assert group(19, 1, "failure") != group(20, 1, "failure")
    # A shared job group would evict a pending resolution when a third run finishes.
    assert len({group(i, 1, "success") for i in (19, 20, 21)}) == 3
    assert "concurrency" not in workflow["jobs"]["resolve"]
