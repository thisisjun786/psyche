"""Require green CI on the current main commit before merging a pull request."""

import json
import os
import subprocess
import sys
from pathlib import Path
from urllib.parse import quote

from scripts.ci import revert_status
from scripts.ci.nightly_issue import Api, _gh, _paged
from scripts.ci.revert_search import Unproved

JOBS = {"Checks", "Rust", "Toolbox"}
FIX = "main-red-fix"


def _push(api: Api, repo: str, base: str) -> str:
    query = f"branch=main&event=push&head_sha={base}&per_page=1"
    runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs?{query}")["workflow_runs"]
    if runs == []:
        return "missing"
    run = runs[0]
    if (run["event"], run["head_branch"], run["head_sha"]) != ("push", "main", base):
        raise ValueError("The latest main push run does not match the base. Update the PR and retry.")
    if run["status"] != "completed":
        raise ValueError("Wait for main push CI to finish and retry.")
    if run["conclusion"] in ("failure", "cancelled"):
        return run["conclusion"]
    if run["conclusion"] != "success":
        raise ValueError("Rerun main push CI to obtain a definitive result.")

    # The latest jobs view retains successful jobs omitted from a failed-jobs-only retry.
    jobs = _paged(api, f"repos/{repo}/actions/runs/{run['id']}/jobs?filter=latest", "jobs")
    required = [job for job in jobs if job["name"] in JOBS]
    if len(required) != len(JOBS) or {job["name"] for job in required} != JOBS:
        raise ValueError("Expected one result each for Checks, Rust and Toolbox. Rerun main CI.")
    if any(job["status"] != "completed" or job["conclusion"] != "success" for job in required):
        raise ValueError("Checks, Rust and Toolbox must all pass. Rerun main CI.")
    return "success"


def _full_dispatch(api: Api, repo: str, base: str) -> bool:
    query = f"branch=main&event=workflow_dispatch&head_sha={base}"
    runs = _paged(api, f"repos/{repo}/actions/workflows/ci.yml/runs?{query}", "workflow_runs")
    # Ignore probes, but never skip a newer full run to find an older success.
    for run in runs:
        if run.get("display_title") != f"Full CI {base}":
            continue
        if (run["event"], run["head_branch"], run["head_sha"]) != ("workflow_dispatch", "main", base):
            return False
        if run["status"] != "completed" or run["conclusion"] != "success":
            return False
        try:
            return revert_status.verify(api, repo, "main", base, run["id"]) == dict.fromkeys(JOBS, "success")
        except Unproved:
            return False
    return False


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
    result = _push(api, repo, base)
    dispatched = result == "missing" and _full_dispatch(api, repo, base)
    pr = api(f"repos/{repo}/pulls/{number}")
    if (pr["state"] != "open" or pr["base"]["ref"] != "main" or pr["base"]["sha"] != base
            or pr["head"]["sha"] != head or api(f"repos/{repo}/git/ref/heads/main")["object"]["sha"] != base):
        raise ValueError("The pull request or main changed. Run CI on the current PR.")
    if result == "success":
        return f"Push CI passed on main at {base}."
    if dispatched:
        return f"Full dispatch CI passed on main at {base}."
    if _repair(api, repo, event, pr):
        return f"Authorized {FIX} repair of {base} by PR #{number} at {head}."
    raise ValueError(f"Main CI at {base} ({result}). Retry CI or have a maintainer label a repair PR {FIX}.")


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
