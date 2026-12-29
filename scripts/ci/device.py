"""Track trunk failures through retries, verified repairs and passing CI."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import urlencode

from scripts.ci import revert_finish, revert_probe, revert_status
from scripts.ci.auto_revert import RETRY_PASSED
from scripts.ci.nightly_issue import _gh, _paged
from scripts.ci.revert_publish import create
from scripts.ci.revert_run import failures, git, retry_once, trunk_of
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


def by_actions(item):
    author = item.get("user") or {}
    return all(author.get(k) == v for k, v in revert_status.BOT.items())


def close_issue(api, path, run, *, retry=False):
    issue = api(path)
    if issue["state"] != "open":
        return
    url = run["html_url"] + ("/attempts/2" if retry else "")
    text = f"[CI passed]({url}) at `{run['head_sha']}`."
    if retry:
        text += f" {RETRY_PASSED}"
    # A retry and its workflow_run event can both finish an interrupted close.
    marker = f"<!-- resolved-by-ci:{run['id']} -->"
    comments = _paged(api, f"{path}/comments") if issue.get("comments") else []
    if not any(by_actions(c) and marker in c["body"] for c in comments):
        api(f"{path}/comments", method="POST", body={"body": f"{text}\n\n{marker}"})
    api(path, method="PATCH", body={"state": "closed"})


def resolve(api, repo, run):
    root = f"repos/{repo}/issues"
    query = urlencode({"state": "open", "creator": revert_status.BOT["login"]})
    issues = _paged(api, f"{root}?{query}")
    if not issues:
        return
    tip = run["head_sha"]
    # Only trust commits on the checked-out default branch.
    if not revert_status.SHA.fullmatch(tip) or git("merge-base", tip, "HEAD").strip() != tip:
        return
    # Git lengthens ambiguous abbreviations, so only unique 12-digit IDs match.
    ancestors = set(git("rev-list", "--abbrev-commit", "--abbrev=12", tip).splitlines())
    title = re.compile(rf"CI: {re.escape(run['head_branch'])} failed at ([0-9a-f]{{12}})(?: and was not repaired)?")
    for issue in issues:
        if issue["state"] != "open" or "pull_request" in issue or not by_actions(issue):
            continue
        match = title.fullmatch(issue["title"])
        if not match or match[1] not in ancestors:
            continue
        # An older success can finish after a different run failed on the same commit.
        if match[1] == tip[:12] and issue["created_at"] >= run["created_at"]:
            body = issue.get("body") or ""
            url = run["html_url"]
            if run["run_attempt"] < 2 or not body.startswith((
                f"[Initial failure]({url}/attempts/1).", f"CI failed at {tip} ({url}),"
            )):
                continue
        close_issue(api, f"{root}/{issue['number']}", run)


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
            if reason == RETRY_PASSED:
                # A token-triggered retry may not emit a workflow_run event.
                close_issue(api, f"{root}/{issue}", run, retry=True)
            else:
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
    if run["path"] != ".github/workflows/ci.yml" or run["head_branch"] != trunk_of(event):
        return
    if sys.argv[1:] == ["resolve"]:
        full = (run["event"] == "workflow_dispatch" and run.get("display_title") == f"Full CI {run['head_sha']}")
        if run["conclusion"] == "success" and (run["event"] in ("push", "schedule") or full):
            resolve(_gh, os.environ["GITHUB_REPOSITORY"], run)
    elif run["event"] in ("push", "schedule") and run["run_attempt"] == 1 and run["conclusion"] == "failure":
        handle(_gh, os.environ["GITHUB_REPOSITORY"], run, sys.argv[1])


if __name__ == "__main__":
    main()
