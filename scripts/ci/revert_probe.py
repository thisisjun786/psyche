"""Read attempt-specific CI evidence without executing code from the candidate."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import time
from http.client import HTTPException
from urllib.parse import quote

from scripts.ci.flaky_checks import _job_log
from scripts.ci.nightly_issue import patiently
from scripts.ci.revert_search import Unproved
from scripts.ci.revert_status import RUST_LANES, failed_jobs

EXECUTION_JOBS = {
    "checks": "Checks",
    "toolbox": "Toolbox",
    **{key: name for key, (name, _) in RUST_LANES.items()},
}
# Older attempts have an unsplit Rust job. Its name now belongs to the summary.
JOBS = {**EXECUTION_JOBS, "rust": "Rust", "runtime": "Runtime"}
SHA = re.compile(r"[0-9a-f]{40}")


def _gh(path: str, body: dict | None = None) -> str:
    args = ["gh", "api", path]
    if body is not None:
        args.extend(["--method", "POST", "--input", "-"])
    try:
        return subprocess.run(
            args, input=json.dumps(body) if body is not None else None,
            check=True, capture_output=True, encoding="utf-8", timeout=60,
        ).stdout
    except (OSError, subprocess.SubprocessError, UnicodeError):
        raise Unproved(f"Could not read {path} from GitHub.") from None


def _api(path: str, body: dict | None = None) -> dict:
    def ask() -> dict:
        answer = _gh(path, body)
        try:
            result = json.loads(answer)
        except ValueError:
            raise Unproved(f"GitHub gave no valid answer to {path}.") from None
        if not isinstance(result, dict):
            raise Unproved(f"GitHub gave no valid answer to {path}.")
        return result

    # The one request here with a body starts a probe. A second probe only reads, and no result of the first is used.
    return patiently(ask)


def _positive(value: object) -> bool:
    return type(value) is int and value > 0


def _validate(repo: str, job: str) -> None:
    if job not in JOBS or not re.fullmatch(r"[\w-]+/[\w-][\w.-]*", repo):
        raise Unproved("Unknown repository or CI job.")


def failed_lane(names: set[str]) -> list[str]:
    """Only siblings can share a build failure. Keep their order stable across attempts."""
    keys = [key for key, name in EXECUTION_JOBS.items() if name in names]
    if len(keys) != len(names) or len({key.partition(":")[0] for key in keys}) != 1:
        raise Unproved("Expected a single identifiable failed lane.")
    return keys


def _rows(repo: str, run_id: int, attempt: int, job: str) -> dict[str, dict]:
    _validate(repo, job)
    if not _positive(run_id) or not _positive(attempt):
        raise Unproved("Invalid run or attempt.")
    page = _api(f"repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100")
    jobs = page.get("jobs")
    if (not isinstance(jobs, list) or page.get("total_count") != len(jobs)
            or not all(isinstance(row, dict) for row in jobs)):
        raise Unproved("Incomplete job list.")
    keys = [job]
    failed = failed_jobs(jobs)
    if job in RUST_LANES and JOBS[job] in failed:
        keys = failed_lane(failed)
    rows = {}
    for key in keys:
        matches = [row for row in jobs if row.get("name") == JOBS[key]]
        if len(matches) != 1:
            raise Unproved("Missing or ambiguous CI job.")
        row = matches[0]
        if (not _positive(row.get("id")) or row.get("run_id") != run_id or row.get("run_attempt") != attempt
                or row.get("status") != "completed" or row.get("conclusion") not in ("success", "failure")):
            raise Unproved("No definitive job result for this attempt.")
        rows[key] = row
    if len({row["id"] for row in rows.values()}) != len(rows):
        raise Unproved("Duplicate CI job identity.")
    return rows


def _log(repo: str, row: dict) -> str:
    def ask() -> str:
        try:
            return _job_log(repo)(row["id"])
        except (OSError, RuntimeError, HTTPException, ValueError):
            raise Unproved(f"Could not read the log of job {row['id']} from GitHub.") from None

    raw = patiently(ask)
    clean = re.sub(r"\x1b\[[0-9;]*m", "", raw)
    return re.sub(r"(?m)^\ufeff?\d{4}-\d\d-\d\dT[\d:.]+Z ", "", clean)


def _tap_failures(log: str) -> list[tuple[str, str]]:
    """Node prints failed children first, then a subtestsFailed summary per enclosing group."""
    failures = []
    child_indent = -1
    lines = log.splitlines()
    for index, line in enumerate(lines):
        header = re.fullmatch(r"( *)not ok (.*)", line)
        if not header:
            continue
        indent, result = header.groups()
        name = re.fullmatch(r"\d+ - (.+)", result)
        prefix = indent + "  "
        if not name or index + 1 >= len(lines) or lines[index + 1] != prefix + "---":
            raise Unproved("Incomplete TAP result.")
        location = None
        summary = False
        for position in range(index + 2, len(lines)):
            row = lines[position]
            if not row.startswith(prefix) or row == prefix + "...":
                break
            field = row[len(prefix):]
            if field == "failureType: 'subtestsFailed'":
                summary = True
            if match := re.fullmatch(r"location: '([^']+\.mjs:\d+:\d+)'", field):
                location = match[1]
        if summary:
            if child_indent <= len(indent):
                raise Unproved("Missing failed TAP child.")
        elif location:
            failures.append((name[1], location))
        else:
            raise Unproved("Incomplete TAP result.")
        child_indent = len(indent)
    return failures


# These ci.yml steps emit identifiable Rust failures. The log covers the whole job.
_RUST_STEPS = {
    "rust-workspace": {
        "Lint workspace": "clippy",
        "Test workspace": "nextest",
        "Test workspace doctests": "doctest",
    },
    "rust-umbrella": {
        "Run a second core without Psyche Core on disk": "test",
        "Lint the parts without their options": "clippy",
        "Boot and run a core without optional parts": "nextest",
        "Test the kit and the backend without their options": "nextest",
    },
    "rust-kits-icarus": {
        "Lint Icarus replay": "clippy",
        "Test Icarus replay": "nextest",
        "Lint Icarus kit": "clippy",
        "Test Icarus kit": "nextest",
    },
    "rust-kits-storage": {
        "Lint seat kit": "clippy",
        "Test seat kit": "nextest",
        "Test memory recovery and build the ledger verifier": "nextest",
    },
    "postgres-seat-run": {
        "Check PostgreSQL migrations and seat contracts": "test",
        "Commit the hub's ledger with the product's own records": "test",
        "Run a hub with its jobs in PostgreSQL": "test",
        "Bring the files of a hub back in step with its jobs": "test",
        "Keep, fork, delete and restore conversations in PostgreSQL": "test",
        "Keep a conversation and the directory of people without any view": "test",
        "Keep, find, delete and restore the originals of captures": "test",
        "Lead a memory back to all three stores of originals, also after a restore": "test",
        "Rehearse storage recovery and local Git restoration": "test",
        "Restore journals, exclusions and operator approvals": "test",
        "Take issues to their merge with the built-in Git server alone": "test",
        "Keep a file of every place once": "test",
        "Live through a year of memories, their archive and withdrawals": "test",
        "Kill and recover PostgreSQL clients": "test",
        "Check local engine storage selection": "test",
        "Fill the views of Lachesis and Clotho from a real conversation": "test",
        "Verify live withdrawal and recovery of a pre-withdrawal snapshot": "test",
        "Follow a folder and its documents with the records in PostgreSQL": "test",
        "Collect for training, export and survive a store that hangs": "test",
        "Check sparse pages, withdrawal plans and competing writers": "test",
        "Keep, restore and separate the messages that were read in": "test",
        "Open, stop and forget spaces by talking": "test",
        "Check the recall index, its upgrades and owner isolation": "test",
        "Preserve conversation order after withdrawal and restart": "test",
        "Withdraw either original on both seats with the PostgreSQL index": "test",
    },
    "postgres-update-run": {
        "Start, kill and stop the managed server": "test",
    },
}


def _failure(job: str, row: dict, log: str) -> tuple[str, object, bool]:
    steps = row.get("steps")
    if not isinstance(steps, list) or not all(isinstance(step, dict) for step in steps):
        raise Unproved("Missing CI steps.")
    failed = [s.get("name") for s in steps if s.get("conclusion") == "failure"]
    if len(failed) != 1 or not isinstance(failed[0], str):
        raise Unproved("Expected one failed step.")
    step = failed[0]
    if re.search(r"(?i)no space left on device|out of memory|signal: 9|connection reset|"
                 r"operation was canceled|runner lost communication|process completed with exit code 137", log):
        raise Unproved("Possible runner failure.")
    lane = job.partition(":")[0]
    if lane == "postgres-seat-run" and "connection refused" in log.lower():
        raise Unproved("Possible database outage.")

    # Keep source coordinates and test identities. Ignore runner clocks, TAP ordinals,
    # build hashes and nextest durations. A repeated nextest summary counts once.
    evidence = []
    errors = []
    command = _RUST_STEPS.get(lane, {}).get(step)
    if job in ("rust", "runtime") and (legacy := re.match(r"Run cargo (clippy|test|nextest) ", step)):
        command = legacy[1]
    if command:
        # A truncated log may name just one of the failures counted in the summary.
        if re.search(r"(?m)^error: .* previous errors\b|"
                     r"^(?:test result: | *Summary ).*\b(?:[2-9]|\d{2,}) failed\b", log):
            raise Unproved("Multiple Rust failures.")
        # nextest counts tests it could not run separately from ordinary failures.
        if re.search(r"(?m)^ *Summary .*\b[1-9]\d* (?:exec failed|timed out)\b", log):
            raise Unproved("Incomplete nextest run.")
        errors = re.findall(r"(?m)^error\[(E\d{4})\]: (.+)\n +--> (\S+\.rs:\d+:\d+)$", log)
        if len(errors) != len(re.findall(r"(?m)^error(?:\[|: .+\n +-->)", log)):
            raise Unproved("Incomplete compiler diagnostic.")
        results = []
        if command == "nextest":
            results = re.findall(
                r"(?m)^ *FAIL +\[ *\d+(?:\.\d+)?s\] +(?:\( *\d+/ *\d+\) +)?((?!\()\S+ +\S+)$", log
            )
        # Read the status even if the log ends partway through the duration.
        statuses = re.findall(r"(?m)^ *([A-Z][A-Z0-9 +/-]*?) +\[", log)
        if set(statuses) - {"START", "PASS", "SKIP", "SLOW", "FAIL"}:
            raise Unproved("Unexpected nextest status.")
        if len(results) != statuses.count("FAIL"):
            raise Unproved("Incomplete or unexpected nextest result.")
        evidence.extend(set(results))
        if command in ("test", "doctest"):
            if command == "doctest":
                suite = r"^ *Doc-tests ([\w-]+)$"
                name = r"test (\S+\.rs - (?:\S+ )?\(line \d+\)) \.\.\. FAILED"
            else:
                suite = r"/(?:deps|build/[\w-]+/[a-f0-9]+/out)/([\w-]+)-[a-f0-9]+\)$"
                name = r"test ([\w:]+) \.\.\. FAILED"
            binary = None
            for line in log.splitlines():
                if line.lstrip().startswith(("Running ", "Doc-tests ")):
                    binary = re.search(suite, line)
                if line.startswith("test ") and line.endswith(" ... FAILED"):
                    test = re.fullmatch(name, line)
                    if not binary or not test:
                        raise Unproved("Missing Rust test identity.")
                    # rustdoc prints a compile error inside the failing example's output.
                    if (command == "doctest" and len(errors) == 1
                            and f"\n---- {test[1]} stdout ----\nerror[" in log):
                        evidence.append((binary[1], test[1], errors.pop()))
                    else:
                        evidence.append((binary[1], test[1]))
        elif re.search(r"(?m)^test .+ \.\.\. FAILED$", log):
            raise Unproved("Unexpected Rust test result.")
        evidence.extend(errors)
    elif job == "checks" and step == "Tests of the scripts":
        evidence.extend(re.findall(r"(?m)^FAILED (tests/ci/\S+\.py::[^\n]+)$", log))
        if len(evidence) != len(re.findall(r"(?m)^(?:FAILED|ERROR) ", log)):
            raise Unproved("Incomplete pytest result.")
    elif job == "toolbox" and step == "Tests of the skills":
        evidence.extend(_tap_failures(log))
    elif job == "toolbox" and step == "Run bun test watch-pr":
        evidence.extend(re.findall(r"(?m)^\(fail\) (.+?)(?: \[[\d.]+ms\])?$", log))
    if len(evidence) != 1:
        raise Unproved("Expected one concrete compiler or test failure.")
    return step, evidence.pop(), bool(errors)


def signature(repo: str, run_id: int, attempt: int, job: str, *,
              dispatch: dict | None = None, target: str | None = None) -> str:
    """Bind the exact set of failing partitions and steps to one concrete failure."""
    rows = _rows(repo, run_id, attempt, job)
    identities = []
    shared_error = None
    for key, row in rows.items():
        if dispatch and (row.get("head_sha") != dispatch["head_sha"] or row["conclusion"] != dispatch["conclusion"]):
            raise Unproved("Job does not match the dispatched run.")
        if not dispatch and row["conclusion"] == "success":
            return ""
        log = _log(repo, row)
        if dispatch:
            # The run SHA identifies the workflow. Check the actual checkout in each log.
            commits = re.findall(
                r"(?m)^(?:##)?\[command\](?:\S+/)?git log -1 --format=%H\n([a-f0-9]{40})$", log
            )
            if commits != [target]:
                raise Unproved("Cannot verify the checkout of the requested target.")
        if row["conclusion"] == "success":
            return ""
        step, evidence, compiler = _failure(key, row, log)
        if len(rows) > 1:
            if not compiler or (shared_error is not None and shared_error != evidence):
                raise Unproved("Partitions did not report the same compiler error.")
            shared_error = evidence
        identities.append((key, step, evidence))
    return hashlib.sha256(json.dumps(identities).encode()).hexdigest()


def probe(repo: str, branch: str, sha: str, job: str) -> str:
    """Dispatch the default branch's workflow and check its checkout before scoring."""
    _validate(repo, job)
    root = f"repos/{repo}"
    if not SHA.fullmatch(sha) or not branch or _api(root).get("default_branch") != branch:
        raise Unproved("Expected a full target SHA and the default branch.")
    ref = _api(f"{root}/git/ref/heads/{quote(branch, safe='/')}").get("object")
    if (not isinstance(ref, dict) or ref.get("type") != "commit"
            or not isinstance(ref.get("sha"), str) or not SHA.fullmatch(ref["sha"])):
        raise Unproved("Missing default branch commit.")
    head = ref["sha"]
    response = _api(f"{root}/actions/workflows/ci.yml/dispatches", {
        "ref": branch, "inputs": {"only": "rust" if job in RUST_LANES else job, "target": sha},
        "return_run_details": True,
    })
    run_id = response.get("workflow_run_id")
    if not _positive(run_id):
        raise Unproved("Dispatch did not identify a run.")

    deadline = time.monotonic() + 30 * 60
    while time.monotonic() < deadline:
        run = _api(f"{root}/actions/runs/{run_id}")
        if (run.get("id") != run_id or run.get("run_attempt") != 1
                or run.get("event") != "workflow_dispatch" or run.get("path") != ".github/workflows/ci.yml"
                or run.get("head_branch") != branch or run.get("head_sha") != head):
            raise Unproved("Dispatch changed workflow, commit or attempt.")
        if run.get("status") == "completed":
            if run.get("conclusion") not in ("success", "failure"):
                raise Unproved("Dispatch did not finish normally.")
            return signature(repo, run_id, 1, job, dispatch=run, target=sha)
        if run.get("status") not in ("queued", "in_progress", "waiting", "pending", "requested"):
            raise Unproved("Unknown dispatch status.")
        time.sleep(15)
    raise Unproved("CI probe exceeded 30 minutes.")
