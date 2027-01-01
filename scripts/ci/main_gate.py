"""Gate a PR on the latest completed main result, independent of its original base."""

import json
import os
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import quote

from scripts.ci import revert_status
from scripts.ci.nightly_issue import Api, _gh, _paged
from scripts.ci.revert_search import Unproved

JOBS = set(revert_status.JOBS)
FIX = "main-red-fix"


def _device_works_on(api: Api, repo: str, run: dict) -> bool:
    # `run-name` in auto-revert.yml carries the ID of the CI run it handles.
    runs = api(f"repos/{repo}/actions/workflows/auto-revert.yml/runs?event=workflow_run&per_page=100")["workflow_runs"]
    return any(device["display_title"] == f"Failed main CI {run['id']}" and device["status"] != "completed"
               for device in runs)


def _latest(api: Api, repo: str, event: str) -> dict | None:
    query = f"branch=main&event={event}&status=completed"
    if event == "workflow_dispatch":
        query += "&actor=" + quote(revert_status.BOT["login"], safe="")
    for page in range(1, 11):
        path = f"repos/{repo}/actions/workflows/ci.yml/runs?{query}&per_page=100&page={page}"
        runs = api(path)["workflow_runs"]
        for run in runs:
            if run["event"] != event or run["head_branch"] != "main":
                raise ValueError("Unexpected CI run outside the requested main history.")
            if run["status"] != "completed":
                continue
            if event == "workflow_dispatch":
                if run.get("display_title") != f"Full CI {run['head_sha']}":
                    continue
            elif run["conclusion"] == "failure" and run["run_attempt"] == 1 and _device_works_on(api, repo, run):
                # The device retries failed push jobs once. Until then the first failure is provisional.
                continue
            return run
        if len(runs) < 100:
            return None
    raise ValueError("Cannot establish the latest main result within GitHub's search limit.")


def _newer(api: Api, repo: str, previous: dict, candidate: dict) -> bool:
    pair = f"{previous['head_sha']}...{candidate['head_sha']}"
    order = api(f"repos/{repo}/compare/{pair}?per_page=1")["status"]
    if order not in ("ahead", "behind"):
        raise ValueError("Cannot order the main CI commits.")
    return order == "ahead"


def _latest_main(api: Api, repo: str) -> dict:
    push = _latest(api, repo, "push")
    full = _latest(api, repo, "workflow_dispatch")
    if not push and not full:
        raise ValueError("No completed main CI result. Run CI on main.")
    if push and full and push["head_sha"] != full["head_sha"]:
        # A late dispatch or rerun of an older commit must not supersede a newer push.
        if _newer(api, repo, push, full):
            return full
    return push or full


def _wait_for_replacement(api: Api, repo: str, run: dict) -> dict:
    # Leave time for the rest of Checks within its ten-minute budget.
    path = f"repos/{repo}/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=100"
    for _ in range(12):
        if run["event"] != "push" or run["conclusion"] != "cancelled":
            break
        pending = any(
            row["run_number"] > run["run_number"] and row["status"] != "completed"
            for row in api(path)["workflow_runs"]
        )
        if pending:
            time.sleep(30)
        # The newer run may have finished between requests. A rerun can
        # also hide the cancellation from the completed history.
        latest = _latest_main(api, repo)
        if latest["head_sha"] != run["head_sha"] and not _newer(api, repo, run, latest):
            break
        run = latest
        if not pending:
            break
    return run


def _push_result(api: Api, repo: str, run: dict) -> str:
    if run["conclusion"] in ("failure", "cancelled"):
        return run["conclusion"]
    if run["conclusion"] != "success":
        raise ValueError("Rerun main push CI to obtain a definitive result.")

    # The latest jobs view retains successful jobs omitted from a failed-jobs-only retry.
    jobs = _paged(api, f"repos/{repo}/actions/runs/{run['id']}/jobs?filter=latest", "jobs")
    required = [job for job in jobs if job["name"] in JOBS]
    if len(required) != len(JOBS) or {job["name"] for job in required} != JOBS:
        raise ValueError("Expected one result each for Checks, Rust, PostgreSQL seat and Toolbox. Rerun main CI.")
    if any(job["status"] != "completed" or job["conclusion"] != "success" for job in required):
        raise ValueError("Checks, Rust, PostgreSQL seat and Toolbox must all pass. Rerun main CI.")
    return "success"


def _dispatch_result(api: Api, repo: str, run: dict) -> str:
    if run["conclusion"] not in ("success", "failure"):
        raise Unproved("No definitive full dispatch result.")
    jobs = revert_status.verify(api, repo, "main", run["head_sha"], run["id"])
    if set(jobs) != JOBS or not set(jobs.values()) <= {"success", "failure"}:
        raise Unproved("Incomplete full dispatch evidence.")
    result = "failure" if "failure" in jobs.values() else "success"
    if result != run["conclusion"]:
        raise Unproved("Full dispatch and job results disagree.")
    return result


def _repair(api: Api, repo: str, event: dict, pr: dict) -> bool:
    # Only the labeling event binds the maintainer's decision to this PR head.
    if event["action"] != "labeled" or event["label"]["name"] != FIX:
        return False
    if pr["head"]["repo"]["full_name"] != repo or not any(label["name"] == FIX for label in pr["labels"]):
        return False
    latest = None
    for change in _paged(api, f"repos/{repo}/issues/{event['number']}/events"):
        if change["event"] in ("labeled", "unlabeled") and change["label"]["name"] == FIX:
            latest = change
    if not latest or latest["event"] != "labeled":
        return False
    actor = latest["actor"]["login"]
    if not actor or actor != event["sender"]["login"]:
        return False
    access = api(f"repos/{repo}/collaborators/{quote(actor, safe='')}/permission")
    if access["permission"] not in ("write", "maintain", "admin"):
        return False
    # A PR's base.sha moves with main even when its head has fallen behind.
    base, head = pr["base"]["sha"], pr["head"]["sha"]
    comparison = api(f"repos/{repo}/compare/{base}...{head}?per_page=1")
    return comparison["merge_base_commit"]["sha"] == base


def check(api: Api, repo: str, event: dict) -> str:
    number = event["number"]
    snapshot = event["pull_request"]
    base = snapshot["base"]["sha"]
    head = snapshot["head"]["sha"]
    if snapshot["base"]["ref"] != "main" or not base or not head:
        raise ValueError("Expected a pull request targeting main with base and head commits.")
    run = _latest_main(api, repo)
    if event["action"] != "labeled" or event["label"]["name"] != FIX:
        run = _wait_for_replacement(api, repo, run)
    sha = run["head_sha"]
    if not revert_status.SHA.fullmatch(sha):
        raise ValueError("Missing main CI commit.")
    push = run["event"] == "push"
    result = _push_result(api, repo, run) if push else _dispatch_result(api, repo, run)
    pr = api(f"repos/{repo}/pulls/{number}")
    if pr["state"] != "open" or pr["base"]["ref"] != "main" or pr["head"]["sha"] != head:
        raise ValueError("The pull request changed. Run CI on the current PR.")
    if result == "success":
        source = "Push" if push else "Full dispatch"
        return f"{source} CI passed on main at {sha}."
    if (sha == base == pr["base"]["sha"] and _repair(api, repo, event, pr)
            and api(f"repos/{repo}/git/ref/heads/main")["object"]["sha"] == base):
        return f"Authorized {FIX} repair of {base} by PR #{number} at {head}."
    raise ValueError(f"Main CI at {sha} ({result}). Retry CI or have a maintainer label a repair PR {FIX}.")


def main() -> int:
    try:
        if os.environ["GITHUB_EVENT_NAME"] != "pull_request":
            raise ValueError("Run this gate on pull_request events only.")
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
        print(check(_gh, os.environ["GITHUB_REPOSITORY"], event))
    except (OSError, subprocess.SubprocessError, KeyError, TypeError, ValueError) as error:
        print(f"Main gate blocked: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
