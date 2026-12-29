"""Wait for the review bot's current verdict and all discussion threads on one PR."""

import json
import os
import re
import time
from pathlib import Path

from scripts.ci.codex_review_gate import CODEX_BOT, _gh_graphql, _gh_list

MARKER = re.compile(r"<!--\s*codex-review-state:v1\s+(.*?)\s*-->", re.DOTALL)
QUERY = """
query($owner: String!, $name: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      isDraft headRefOid
      labels(first: 100) { nodes { name } }
      reviewThreads(first: 100, after: $cursor) {
        nodes { isResolved }
        pageInfo { hasNextPage endCursor }
      }
    }
  }
}
"""


def latest_review(comments):
    """An invalid update must never revive a previous passing verdict."""
    candidates = []
    for comment in comments:
        if (comment.get("user") or {}).get("login", "").lower() != CODEX_BOT:
            continue
        matches = MARKER.findall(comment.get("body") or "")
        if matches:
            candidates.append((comment.get("updated_at") or comment.get("created_at"), matches[-1]))
    if not candidates:
        return {}
    if all(stamp for stamp, _ in candidates):
        candidates.sort(key=lambda entry: entry[0])
    try:
        state = json.loads(candidates[-1][1])
    except ValueError:
        return {}
    if isinstance(state, dict):
        review = state.get("code_review", state.get("codeReview"))
        if isinstance(review, dict):
            return review
    return {}


def judge(pr, current, unresolved, review):
    if current["headRefOid"] != pr["head"]["sha"]:
        return "fail", "The PR head changed during this run."
    if current["isDraft"]:
        return "pass", "Draft, review is enforced when ready."
    if (pr["head"]["repo"] and pr["head"]["repo"]["full_name"] == pr["base"]["repo"]["full_name"]
            and pr["user"]["login"] in ("github-actions[bot]", "github-actions")
            and pr["head"]["ref"].startswith(("revert/", "auto-revert/"))):
        return "pass", "Automated repair PR."
    if any(label["name"] == "skip-review-gate" for label in current["labels"]["nodes"]):
        return "pass", "Bypassed via skip-review-gate."
    if review.get("commit_sha") != current["headRefOid"]:
        return "pending", "Waiting for review of this commit."
    if review.get("status") == "failed":
        return "fail", "Automated review failed."
    if review.get("status") != "completed":
        return "pending", "Review in progress."
    if unresolved or review.get("has_unresolved_findings") is True:
        return "fail", "Unresolved review threads or findings remain."
    return "pass", "Review completed with no unresolved threads or findings."


def inspect(repo, pr):
    number = pr["number"]
    comments = _gh_list(f"repos/{repo}/issues/{number}/comments?per_page=100")
    variables = {"number": number}
    unresolved = 0
    while True:
        current = _gh_graphql(repo, QUERY, **variables)["pullRequest"]
        threads = current["reviewThreads"]
        unresolved += sum(not thread["isResolved"] for thread in threads["nodes"])
        page = threads["pageInfo"]
        if not page["hasNextPage"]:
            return judge(pr, current, unresolved, latest_review(comments))
        if not page["endCursor"] or page["endCursor"] == variables.get("cursor"):
            raise ValueError("Incomplete review thread response")
        variables["cursor"] = page["endCursor"]


def main():
    pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["pull_request"]
    start = time.monotonic()
    while True:
        state, reason = inspect(os.environ["GITHUB_REPOSITORY"], pr)
        elapsed = int(time.monotonic() - start)
        print(f"[{elapsed}s/600s] {state}: {reason}", flush=True)
        if state != "pending":
            break
        if elapsed >= 600:
            state, reason = "fail", f"Review timed out. {reason}"
            break
        time.sleep(min(15, 600 - elapsed))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        print(f"### Automated Review — {state.upper()}\n\n`{pr['head']['sha'][:7]}` ({elapsed}s) {reason}", file=summary)
    return 0 if state == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
