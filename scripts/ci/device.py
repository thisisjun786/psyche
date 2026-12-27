"""Retry failed push jobs once, then propose only a separately confirmed inverse."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlencode

from scripts.ci import revert_finish, revert_probe, revert_status
from scripts.ci.nightly_issue import _gh
from scripts.ci.revert_publish import create
from scripts.ci.revert_run import failures, retry_once, trunk_of
from scripts.ci.revert_search import Unproved, search


def _earlier_successes(api, repo, run, event):
    # GitHub caps filtered workflow searches at 1,000 results.
    for page in range(1, 11):
        query = urlencode({"branch": run["head_branch"], "event": event, "status": "success",
                           "per_page": 100, "page": page})
        runs = api(f"repos/{repo}/actions/workflows/ci.yml/runs?{query}")["workflow_runs"]
        for previous in sorted(runs, key=lambda r: r["run_number"], reverse=True):
            if (previous["run_number"] < run["run_number"] and previous["conclusion"] == "success"
                    and previous["head_branch"] == run["head_branch"] and previous["event"] == event):
                yield previous
        if len(runs) < 100:
            break


def last_green(api, repo, run):
    # Keep probes out of the push history, but prefer a newer verified token merge.
    baseline = next(_earlier_successes(api, repo, run, run["event"]), None)
    for previous in _earlier_successes(api, repo, run, "workflow_dispatch"):
        if baseline and previous["run_number"] <= baseline["run_number"]:
            break
        sha = previous["head_sha"]
        if (previous.get("display_title") == f"Full CI {sha}"
                and previous.get("actor", {}).get("id") == revert_status.BOT["id"]
                and revert_status.verify(api, repo, run["head_branch"], sha, previous["id"])
                == dict.fromkeys(revert_status.JOBS, "success")):
            return sha
    if baseline:
        return baseline["head_sha"]
    raise Unproved("No comparable green run. Investigate manually.")


def identify(api, repo, run):
    path = f"repos/{repo}/actions/runs/{run['id']}"
    failed = failures(api, path, 1)
    jobs = [key for key, name in revert_probe.EXECUTION_JOBS.items() if name in failed]
    if len(failed) != 1 or len(jobs) != 1:
        raise Unproved("Expected a single identifiable failed job.")
    job, branch = jobs[0], run["head_branch"]
    evidence = revert_probe.signature(repo, run["id"], 1, job)
    if not evidence or evidence != revert_probe.signature(repo, run["id"], 2, job):
        raise Unproved("Different failures across attempts.")
    if api(f"repos/{repo}/git/ref/heads/{branch}")["object"]["sha"] != run["head_sha"]:
        raise Unproved("Branch moved. Inspect the newer push.")
    return search(last_green(api, repo, run), run["head_sha"],
                  lambda sha: revert_probe.probe(repo, branch, sha, job), evidence)


def handle(api, repo, run, phase):
    branch, tip = run["head_branch"], run["head_sha"]
    root = f"repos/{repo}/issues"
    if phase == "investigate":
        issue = api(root, method="POST", body={
            "title": f"CI: {branch} failed at {tip[:12]}",
            "body": f"[Initial failure]({run['html_url']}/attempts/1). "
                    "Check the failed jobs and the retry before approving a repair.",
        })["number"]
    else:
        issue = int(os.environ["ISSUE"])

    def comment(text):
        api(f"{root}/{issue}/comments", method="POST", body={"body": text})

    try:
        if phase == "publish":
            culprit = os.environ["CULPRIT"]
            number, sha = create(api, repo, branch, tip, culprit, issue)
            comment(f"Draft #{number} will be tested at `{sha}`.")
            run_id = revert_finish.full(api, repo, f"revert/{culprit}-{tip}", sha)
            with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
                print(f"pull={number}\nsha={sha}\nrun={run_id}", file=output)
            return
        if phase in ("mirror", "merge"):
            args = (api, repo, branch, tip, os.environ["CULPRIT"], int(os.environ["PULL"]),
                    os.environ["SHA"], int(os.environ["RUN_ID"]))
            if phase == "mirror":
                revert_status.mirror(*args)
                with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
                    print("verified=yes", file=output)
            else:
                commit, followup = revert_finish.merge(*args)
                comment(f"Full CI passed after the repair at `{commit}` (run {followup}).")
                api(f"{root}/{issue}", method="PATCH", body={"state": "closed"})
            return
        if reason := retry_once(api, repo, run):
            comment(reason)
            return
        culprit = identify(api, repo, run)
        comment(f"Failure confirmed on `{culprit}`. Preparing a draft. If publication fails, repair manually.")
        with Path(os.environ["GITHUB_OUTPUT"]).open("a") as output:
            print(f"issue={issue}\nculprit={culprit}", file=output)
    except Unproved as error:
        comment(f"Manual investigation required. {error}")
    except (OSError, KeyError, ValueError, TypeError, subprocess.SubprocessError):
        comment("Investigation or publication failed. Review the Actions run and repair manually.")
        raise


def main():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    run = event["workflow_run"]
    if (run["path"] == ".github/workflows/ci.yml" and run["head_branch"] == trunk_of(event)
            and run["event"] in ("push", "schedule") and run["run_attempt"] == 1
            and run["conclusion"] == "failure"):
        handle(_gh, os.environ["GITHUB_REPOSITORY"], run, sys.argv[1])


if __name__ == "__main__":
    main()
