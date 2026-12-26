"""Dispatch real CI on the inverse and on the merge made with the workflow token."""

import time

from scripts.ci.revert_search import Unproved
from scripts.ci.revert_status import verify


def full(api, repo, ref, sha):
    root = f"repos/{repo}"
    if api(f"{root}/git/ref/heads/{ref}")["object"]["sha"] != sha:
        raise Unproved("The branch moved before full CI.")
    response = api(f"{root}/actions/workflows/ci.yml/dispatches", method="POST", body={
        "ref": ref, "inputs": {"only": "all", "target": ""}, "return_run_details": True,
    })
    run_id = response["workflow_run_id"]
    if type(run_id) is not int or run_id <= 0:
        raise Unproved("No full run ID.")
    deadline = time.monotonic() + 30 * 60
    while time.monotonic() < deadline:
        run = api(f"{root}/actions/runs/{run_id}")
        if run["head_sha"] != sha or run["head_branch"] != ref or run["run_attempt"] != 1:
            raise Unproved("The full run changed commits or attempts.")
        if run["status"] == "completed":
            return run_id
        time.sleep(15)
    raise Unproved("Full CI did not finish.")


def merge(api, repo, branch, tip, culprit, number, sha, run_id):
    root = f"repos/{repo}"
    ref = f"revert/{culprit}-{tip}"
    if set(verify(api, repo, ref, sha, run_id).values()) != {"success"}:
        raise Unproved("CI did not pass on the inverse.")

    def current():
        pr = api(f"{root}/pulls/{number}")
        if (pr["state"] != "open" or pr["user"]["id"] != 41898282 or pr["user"]["login"] != "github-actions[bot]"
                or pr["head"]["repo"]["full_name"] != repo or pr["head"]["ref"] != ref or pr["head"]["sha"] != sha
                or pr["base"]["ref"] != branch or pr["base"]["sha"] != tip
                or api(f"{root}/git/ref/heads/{branch}")["object"]["sha"] != tip):
            raise Unproved("The bot PR or its base changed.")
        return pr

    draft = current()
    if not draft["draft"]:
        raise Unproved("The draft was changed outside this investigation.")
    result = api("graphql", method="POST", body={
        "query": """mutation($id:ID!) {
          markPullRequestReadyForReview(input:{pullRequestId:$id}) { pullRequest { id isDraft } }
        }""",
        "variables": {"id": draft["node_id"]},
    })
    ready = result["data"]["markPullRequestReadyForReview"]["pullRequest"]
    if ready != {"id": draft["node_id"], "isDraft": False}:
        raise Unproved("Cannot mark the verified draft ready.")
    # No bypass. The ruleset checks the statuses, base and review threads, and GitHub calls the PR "blocked" when one is
    # missing. "unstable" only means that a check no rule asks for is unfinished or red.
    for _ in range(24):
        pr = current()
        if not pr["draft"] and pr["mergeable"] is True and pr["mergeable_state"] in ("clean", "unstable"):
            break
        time.sleep(5)
    else:
        raise Unproved("GitHub still blocks the repair. Check conflicts, required checks and review threads.")
    merged = api(f"{root}/pulls/{number}/merge", method="PUT", body={"sha": sha, "merge_method": "merge"})
    if not merged["merged"]:
        raise Unproved("GitHub refused the merge.")
    # A merge made by GITHUB_TOKEN does not fire a push workflow.
    commit = merged["sha"]
    followup = full(api, repo, branch, commit)
    if set(verify(api, repo, branch, commit, followup).values()) != {"success"}:
        raise Unproved(f"Repair merged but full CI failed at {commit}. Keep merging closed.")
    return commit, followup
