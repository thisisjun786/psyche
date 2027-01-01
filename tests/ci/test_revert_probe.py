"""Exercise Actions evidence with recorded shapes and no network access."""

import json
import re
import subprocess
from http.client import IncompleteRead
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci import revert_probe as ci
from scripts.ci.revert_search import Unproved
from tests.ci import _gha_expr as gha

HEAD = "a" * 40
TARGET = "b" * 40
RUST = "Run cargo test --locked --workspace"
ERROR = "error[E0063]: missing field `goal`\n  --> src/lib.rs:8:2"
CHECKOUT = f"[command]/usr/bin/git log -1 --format=%H\n{TARGET}\n"


def job(name="Rust", step=RUST, result="failure"):
    return {
        "id": 31, "run_id": 17, "run_attempt": 1, "name": name, "head_sha": HEAD,
        "status": "completed", "conclusion": result, "steps": [{"name": step, "conclusion": result}],
    }


@pytest.fixture
def actions(monkeypatch):
    responses = {
        "": {"default_branch": "main"},
        "/git/ref/heads/main": {"object": {"type": "commit", "sha": HEAD}},
        "/actions/workflows/ci.yml/dispatches": {"workflow_run_id": 17},
        "/actions/runs/17": {
            "id": 17, "run_attempt": 1, "event": "workflow_dispatch", "path": ".github/workflows/ci.yml",
            "head_branch": "main", "head_sha": HEAD, "status": "completed", "conclusion": "failure",
        },
        "/actions/runs/17/attempts/1/jobs?per_page=100": {"jobs": [job()], "total_count": 1},
        "/actions/jobs/31/logs": CHECKOUT + ERROR,
    }

    def gh(args, *, input, check, capture_output, encoding, timeout):
        assert args[:2] == ["gh", "api"] and args[2].startswith("repos/o/r")
        assert check and capture_output and encoding == "utf-8" and 0 < timeout <= 60
        route = args[2].removeprefix("repos/o/r")
        if route.endswith("/logs"):
            # `gh api` refuses a log with terminal escapes, and every log of a runner has them.
            raise subprocess.CalledProcessError(1, args)
        if route.endswith("/dispatches"):
            assert args[3:] == ["--method", "POST", "--input", "-"]
            assert json.loads(input) == {
                "ref": "main", "inputs": {"only": "rust", "target": TARGET}, "return_run_details": True,
            }
        else:
            assert input is None and len(args) == 3
        data = responses[route]
        if callable(data):
            data = data()
        return subprocess.CompletedProcess(args, 0, stdout=data if isinstance(data, str) else json.dumps(data))

    def job_log(repo):
        assert repo == "o/r"
        return lambda job_id: responses[f"/actions/jobs/{job_id}/logs"]

    monkeypatch.setattr(ci.subprocess, "run", gh)
    monkeypatch.setattr(ci.time, "sleep", lambda seconds: None)
    monkeypatch.setattr(ci, "_job_log", job_log, raising=False)
    return responses


JOBS = "/actions/runs/17/attempts/1/jobs?per_page=100"
LOG = "/actions/jobs/31/logs"
RUN = "/actions/runs/17"


@pytest.mark.parametrize("key,step,log", [
    ("rust", RUST, ERROR),
    ("rust", RUST, "     Running unittests src/lib.rs (target/debug/deps/app-abc123)\ntest tests::goal ... FAILED"),
    ("checks", "Tests of the scripts", "FAILED tests/ci/test_example.py::test_goal - AssertionError"),
    ("runtime", "Run cargo nextest run --locked", "        FAIL [   0.042s] runtime::unit tests::goal"),
    ("runtime", "Run cargo nextest run --locked", "        FAIL [   0.042s] ( 21/155) runtime::unit tests::goal"),
    ("toolbox", "Tests of the skills", "not ok 9 - goal\n  ---\n  duration_ms: 42\n  location: 'test.mjs:9:1'"),
    ("toolbox", "Run bun test watch-pr", "(fail) goal [2.00ms]"),
])
def test_exact_opaque_signature(actions, key, step, log):
    actions[JOBS]["jobs"] = [job(key.title(), step)]
    actions[LOG] = log
    original = ci.signature("o/r", 17, 1, key)
    assert re.fullmatch("[a-f0-9]{64}", original)
    actions[LOG] = "\n".join("2026-12-25T12:00:01.000Z " + line for line in
                            log.replace("0.042", "0.200").replace("2.00ms", "4.50ms").splitlines())
    assert ci.signature("o/r", 17, 1, key) == original
    actions[LOG] = log.replace("goal", "other")
    assert ci.signature("o/r", 17, 1, key) != original


NEXTEST = "        FAIL [   0.042s] ( 21/155) suite::unit tests::goal"
LIBTEST = "     Running tests/seat.rs (target/debug/deps/seat-abc123)\ntest tests::goal ... FAILED"
DOCTEST = "   Doc-tests app\ntest src/lib.rs - goal (line 8) ... FAILED"
POSTGRES_STEP = "Check PostgreSQL migrations and seat contracts"


def named_signature(actions, lane, step, log):
    actions[JOBS]["jobs"] = [job(ci.EXECUTION_JOBS[lane], step)]
    actions[LOG] = log
    return ci.signature("o/r", 17, 1, lane)


def test_revert_fingerprints_follow_workflow(actions):
    workflow = Path(__file__).resolve().parents[2] / ".github/workflows/ci.yml"
    jobs = YAML(typ="safe").load(workflow.read_text(encoding="utf-8-sig"))["jobs"]
    logs = {"clippy": ERROR, "nextest": NEXTEST, "test": LIBTEST, "doctest": DOCTEST}
    expected = {}
    for key, (name, _) in ci.RUST_LANES.items():
        lane, _, shard = key.partition(":")
        job = jobs[lane]
        shards = job.get("strategy", {}).get("matrix", {}).get("shard", [1])
        ctx = {"github": {"event_name": "push"}, "matrix": {"shard": int(shard or 1)},
               "strategy": {"job-total": len(shards)}}
        assert gha.render(job["name"], ctx) == name
        for step in job["steps"]:
            if not gha.condition(step.get("if"), ctx):
                continue
            run = step.get("run", "")
            # Both wrappers run ordinary cargo tests. The update rehearsal runs
            # two quiet suites concurrently, so it cannot identify one binary.
            if "--test-second-core" in run or "crash/live.sh --joint" in run:
                command = "test"
            elif re.search(r"\bcargo\s+nextest\s+run\b", run):
                command = "nextest"
            elif re.search(r"\bcargo\s+test\b", run):
                command = "doctest" if "--doc" in run else "test"
            elif re.search(r"\bcargo\s+clippy\b", run):
                command = "clippy"
            else:
                continue
            expected.setdefault(lane, {})[step["name"]] = command
            signature = named_signature(actions, key, step["name"], logs[command])
            assert re.fullmatch("[a-f0-9]{64}", signature), (key, step["name"])
    assert ci._RUST_STEPS == expected


@pytest.mark.parametrize("lane,step,log", [
    ("rust-workspace:2", "Lint workspace", ERROR),
    ("rust-workspace", "Test workspace", NEXTEST),
    ("rust-workspace:3", "Test workspace doctests", DOCTEST),
    ("rust-kits-icarus", "Lint Icarus replay", ERROR),
    ("rust-kits-icarus", "Test Icarus replay", NEXTEST),
    ("rust-kits-icarus", "Test Icarus kit", NEXTEST),
    ("rust-kits-storage", "Test seat kit", NEXTEST),
    ("rust-kits-storage", "Test memory recovery and build the ledger verifier", NEXTEST),
    ("postgres-seat-run", POSTGRES_STEP, LIBTEST),
    ("postgres-seat-run:3", "Check local engine storage selection", ERROR),
])
def test_named_step_identifies_one_failure(actions, lane, step, log):
    original = named_signature(actions, lane, step, log)
    assert re.fullmatch("[a-f0-9]{64}", original)
    assert named_signature(actions, lane, step, log.replace("goal", "other")) != original


def test_nextest_summary_repeats_one_failure_in_its_own_lane(actions):
    summary = NEXTEST.replace("( 21/155) ", "")
    retry = NEXTEST.replace("0.042", "0.200").replace("21/155", "17/ 99")
    original = named_signature(actions, "rust-workspace", "Test workspace", NEXTEST + "\n" + summary)
    assert named_signature(actions, "rust-workspace", "Test workspace", retry) == original
    passed = "        PASS [   0.013s] ( 12/155) suite::unit tests::other"
    assert named_signature(actions, "rust-workspace", "Test workspace", passed + "\n" + retry) == original
    assert named_signature(actions, "rust-kits-storage", "Test seat kit", retry) != original


def test_doctest_and_its_compiler_diagnostic_are_one_failure(actions):
    log = """   Doc-tests trial

running 1 test
test src/lib.rs - example (line 1) ... FAILED

failures:

---- src/lib.rs - example (line 1) stdout ----
error[E0425]: cannot find function `missing_example` in this scope
 --> src/lib.rs:2:1
  |
2 | missing_example();
  | ^^^^^^^^^^^^^^^ not found in this scope

error: aborting due to 1 previous error

For more information about this error, try `rustc --explain E0425`.
Couldn't compile the test.

failures:
    src/lib.rs - example (line 1)

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
"""

    def signature(text):
        return named_signature(actions, "rust-workspace", "Test workspace doctests", text)

    original = signature(log)
    assert signature(log.replace("0.02s", "0.01s")) == original
    assert signature(log.replace("missing_example", "other")) != original
    assert signature(log.replace("example (line 1)", "other (line 1)")) != original
    with pytest.raises(Unproved):
        signature(log.replace("---- src/lib.rs", "---- src/other.rs"))
    with pytest.raises(Unproved):
        signature(log + ERROR)


@pytest.mark.parametrize("lane,step,log", [
    ("rust-workspace", "Install mold linker", ERROR),
    ("rust-workspace", "Check dependencies", ERROR),
    ("rust-workspace", "Test Icarus kit", NEXTEST),
    ("rust-kits-icarus", "Run cargo nextest run --locked", NEXTEST),
    ("rust-kits-icarus", "Lint Icarus kit", NEXTEST),
    ("rust-kits-storage", "Test seat kit", LIBTEST),
    ("rust-kits-storage", "Test seat kit", NEXTEST + "\n" + NEXTEST.replace("goal", "other")),
    ("rust-workspace", "Test workspace", NEXTEST + "\n    FAIL [   0.020s] suite::unit"),
    ("rust-workspace", "Test workspace", NEXTEST + "\n    TIMEOUT [  30.001s] suite::unit tests::delayed"),
    ("rust-workspace", "Test workspace", NEXTEST + "\n" + ERROR),
    ("rust-workspace", "Test workspace", NEXTEST + "\n" + LIBTEST),
    ("rust-workspace", "Test workspace", NEXTEST + "\nNo space left on device"),
    ("rust-workspace", "Lint workspace", ERROR + "\nerror: unknown attribute\n  --> src/lib.rs:9:4"),
    ("rust-workspace", "Lint workspace", ERROR + "\nerror: could not compile app due to 2 previous errors"),
    ("rust-workspace", "Test workspace doctests", DOCTEST.splitlines()[1]),
    ("postgres-seat-run", POSTGRES_STEP, "test tests::goal ... FAILED"),
    ("postgres-seat-run", POSTGRES_STEP, LIBTEST + "\ntest other ... FAILED"),
    ("postgres-seat-run", POSTGRES_STEP, LIBTEST + "\ntest result: FAILED. 4 passed; 2 failed;"),
    ("postgres-seat-run", POSTGRES_STEP, LIBTEST + "\nConnection refused (os error 111)"),
    ("postgres-seat-run:3", "Check local engine storage selection", LIBTEST + "\nConnection refused (os error 111)"),
    ("postgres-seat-run", POSTGRES_STEP, ERROR + "\n" + ERROR.replace(":8:", ":9:")),
])
def test_named_step_rejects_unproved_failure(actions, lane, step, log):
    with pytest.raises(Unproved):
        named_signature(actions, lane, step, log)


@pytest.mark.parametrize("extra", [
    "       XFAIL [   1.00",
    " FAIL + LEAK [   1.00",
    "     TIMEOUT [",
    "       XFAIL [   0.001s] ( 22/155) suite::unit tests::other",
    " TRY 2 XFAIL [   0.001s] ( 22/155) suite::unit tests::other",
    " FAIL + LEAK [   0.001s] ( 22/155) suite::unit tests::other",
    "   LEAK-FAIL [   0.001s] ( 22/155) suite::unit tests::other",
    " TRY 2 FL+LK [   0.001s] ( 22/155) suite::unit tests::other",
    " FLKY-FL 2/2 [   0.001s] ( 22/155) suite::unit tests::other",
    "     Summary [ 1.000s] 2 tests run: 0 passed, 1 failed, 1 exec failed, 0 skipped",
    "     Summary [ 1.000s] 2 tests run: 0 passed, 1 failed, 1 timed out, 0 skipped",
])
def test_execution_error_alongside_a_test_failure_blocks_rollback(actions, extra):
    with pytest.raises(Unproved):
        named_signature(actions, "rust-workspace", "Test workspace", NEXTEST + "\n" + extra)


@pytest.mark.parametrize("extra,result", [("Rust kits (storage)", "failure"), ("Rust", "timed_out")])
def test_dispatch_rejects_another_failure_alongside_the_selected_lane(actions, extra, result):
    rows = [job("Rust workspace", "Test workspace"), dict(job(extra, result=result), id=32)]
    actions[JOBS] = {"jobs": rows, "total_count": len(rows)}
    actions[LOG] = CHECKOUT + NEXTEST
    with pytest.raises(Unproved):
        ci.probe("o/r", "main", TARGET, "rust-workspace")


@pytest.mark.parametrize("error", [
    OSError("signed address"), RuntimeError("signed address"), IncompleteRead(b"signed address"), ValueError("signed address"),
])
def test_unreadable_log_names_the_request_only(actions, monkeypatch, error):
    def fail(job_id):
        raise error

    monkeypatch.setattr(ci, "_job_log", lambda repo: fail)
    with pytest.raises(Unproved, match="log of job 31") as caught:
        ci.signature("o/r", 17, 1, "rust")
    assert "signed address" not in str(caught.value)


def test_one_bad_answer_is_asked_for_again(actions):
    bad = iter(["", "<html>Bad gateway</html>"])
    row = {"jobs": [job()], "total_count": 1}
    actions[JOBS] = lambda: next(bad, row)
    assert re.fullmatch("[a-f0-9]{64}", ci.signature("o/r", 17, 1, "rust"))


def test_answers_that_stay_bad_name_the_request(actions):
    actions[JOBS] = "<html>Bad gateway</html>"
    with pytest.raises(Unproved, match="attempts/1/jobs") as caught:
        ci.signature("o/r", 17, 1, "rust")
    assert "html" not in str(caught.value)


def test_success_needs_no_failure_log(actions):
    actions[JOBS]["jobs"] = [job(result="success")]
    del actions[LOG]
    assert ci.signature("o/r", 17, 1, "rust") == ""


@pytest.mark.parametrize("rows", [
    [], [job(), job()], [job(result="cancelled")], [job(result="timed_out")],
    [job(result="skipped")], [dict(job(), run_id=18)], [dict(job(), run_attempt=2)],
    [job(step="Set up job")], [dict(job(), steps=job()["steps"] * 2)],
])
def test_missing_or_ambiguous_job(actions, rows):
    actions[JOBS] = {"jobs": rows, "total_count": len(rows)}
    with pytest.raises(Unproved):
        ci.signature("o/r", 17, 1, "rust")


@pytest.mark.parametrize("log", [
    "", "error: could not compile `app`", "Process completed with exit code 1.",
    ERROR + "\nNo space left on device", ERROR + "\n" + ERROR.replace(":8:", ":10:"),
    "test tests::goal ... FAILED", "error[E0063]: missing field `goal`",
])
def test_uncertain_evidence_is_private(actions, log):
    actions[LOG] = "sensitive text\n" + log
    with pytest.raises(Unproved) as error:
        ci.signature("o/r", 17, 1, "rust")
    assert "sensitive" not in str(error.value)


@pytest.mark.parametrize("result", ["success", "failure"])
def test_dispatch_polls_exact_run_and_verifies_checkout(actions, monkeypatch, result):
    actions[JOBS]["jobs"] = [job(result=result)]
    actions[RUN]["conclusion"] = result
    runs = iter([dict(actions[RUN], status="queued", conclusion=None), actions[RUN]])
    actions[RUN] = lambda: next(runs)
    pauses = []
    monkeypatch.setattr(ci.time, "sleep", pauses.append)
    assert ci.probe("o/r", "main", TARGET, "rust") == ci.signature("o/r", 17, 1, "rust")
    assert pauses == [15]


@pytest.mark.parametrize("change", [
    {"id": 19}, {"run_attempt": 2}, {"event": "push"}, {"path": "other.yml"},
    {"head_branch": "topic"}, {"head_sha": TARGET}, {"conclusion": "cancelled"}, {"conclusion": "success"},
])
def test_dispatch_rejects_unrelated_results(actions, change):
    actions[RUN].update(change)
    with pytest.raises(Unproved):
        ci.probe("o/r", "main", TARGET, "rust")


@pytest.mark.parametrize("checkout", ["", CHECKOUT.replace(TARGET, HEAD), CHECKOUT * 2])
def test_success_still_requires_target(actions, checkout):
    actions[RUN]["conclusion"] = "success"
    actions[JOBS]["jobs"] = [job(result="success")]
    actions[LOG] = checkout
    with pytest.raises(Unproved):
        ci.probe("o/r", "main", TARGET, "rust")


def test_never_dispatch_unknown_inputs(actions):
    del actions["/actions/workflows/ci.yml/dispatches"]
    for branch, sha, key in [("topic", TARGET, "rust"), ("main", "HEAD", "rust"), ("main", TARGET, "other")]:
        with pytest.raises(Unproved):
            ci.probe("o/r", branch, sha, key)


def test_no_run_discovery_fallback(actions):
    actions["/actions/workflows/ci.yml/dispatches"] = {}
    with pytest.raises(Unproved):
        ci.probe("o/r", "main", TARGET, "rust")


def test_wait_is_bounded(actions, monkeypatch):
    actions[RUN].update(status="in_progress", conclusion=None)
    clock = iter([0, 1, 1801])
    monkeypatch.setattr(ci.time, "monotonic", lambda: next(clock))
    monkeypatch.setattr(ci.time, "sleep", lambda seconds: None)
    with pytest.raises(Unproved, match="30 minutes"):
        ci.probe("o/r", "main", TARGET, "rust")


@pytest.mark.parametrize("other", [ERROR, ERROR.replace("8:2", "9:2"), NEXTEST, ""])
def test_sibling_partitions_must_prove_one_identical_compiler_error(actions, other):
    rows = [job("Rust workspace", "Test workspace"), dict(job("Rust workspace (2/4)", "Lint workspace"), id=32)]
    actions[JOBS] = {"jobs": rows, "total_count": len(rows)}
    actions["/actions/jobs/32/logs"] = CHECKOUT + other
    if other != ERROR:
        with pytest.raises(Unproved):
            ci.signature("o/r", 17, 1, "rust-workspace")
        return
    first = ci.signature("o/r", 17, 1, "rust-workspace")
    rows.reverse()
    assert ci.probe("o/r", "main", TARGET, "rust-workspace") == first
    actions["/actions/jobs/32/logs"] = CHECKOUT.replace(TARGET, HEAD) + ERROR
    with pytest.raises(Unproved):
        ci.probe("o/r", "main", TARGET, "rust-workspace")
    actions[JOBS] = {"jobs": [rows[1]], "total_count": 1}
    assert ci.signature("o/r", 17, 1, "rust-workspace") != first
