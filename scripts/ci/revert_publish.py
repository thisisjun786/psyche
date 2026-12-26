"""Publish a verified search result as a draft using the workflow's GITHUB_TOKEN."""

import re
from urllib.parse import quote

from scripts.ci.nightly_issue import Api, _paged
from scripts.ci.revert_search import Unproved, _changes, _git, _parents


def _inverse(tip: str, culprit: str) -> tuple[str, list[dict]]:
    if not all(re.fullmatch("[0-9a-f]{40}", sha) for sha in (tip, culprit)):
        raise Unproved("Supply full GitHub commit IDs.")
    history = _git("rev-list", "--first-parent", "--parents", "--reverse", f"{culprit}^1..{tip}", "--")
    merges = [line.split() for line in history.decode("ascii").splitlines()]
    if not merges or merges[0][0] != culprit or merges[-1][0] != tip or any(len(row) != 3 for row in merges):
        raise Unproved("Expected two-parent merges from the culprit to the tip on first-parent history.")

    _, parent, side = merges[0]
    changes = _changes(parent, culprit)
    if not changes:
        raise Unproved("Empty merge. Nothing to revert.")
    directories = {directory for path in changes for directory in _parents(path)}
    entries = []
    # diff-tree with --no-renames reports both the removed and the added path.
    for path, raw in changes.items():
        parts = path.lower().split(b"/")
        if b"migrations" in parts:
            raise Unproved("Repair migrations manually.")
        if parts[:2] == [b".github", b"workflows"]:
            raise Unproved("Review workflow changes manually.")
        if path in directories:
            raise Unproved("File and directory replacement conflicts require manual review.")
        old, new, blob, _, _ = raw[1:].decode("ascii").split()
        if {old, new} - {"000000", "100644", "100755"}:
            raise Unproved("Only regular files can be restored automatically.")
        try:
            name = path.decode("utf-8")
        except UnicodeDecodeError as error:
            raise Unproved("GitHub tree paths must be UTF-8.") from error
        # A null SHA deletes an addition. GitHub still requires its actual mode.
        entries.append({"path": name, "type": "blob", "mode": new if old == "000000" else old,
                        "sha": None if old == "000000" else blob})

    # Inspect every merge, including edits later undone before tip.
    for sha, first, _ in merges[1:]:
        for path in _changes(first, sha):
            if path in changes or path in directories or any(p in changes for p in _parents(path)):
                raise Unproved("A later merge conflicts with the revert.")
    return side, entries


def publish(api: Api, repo: str, branch: str, tip: str, culprit: str, issue: int) -> int:
    return create(api, repo, branch, tip, culprit, issue)[0]


def create(api: Api, repo: str, branch: str, tip: str, culprit: str, issue: int) -> tuple[int, str]:
    """Require a full local history, but never check out or run the candidate."""
    root = f"repos/{repo}"

    def check_tip():
        if (branch != "device-trial" or api(root)["default_branch"] != "main") or api(f"{root}/git/ref/heads/{quote(branch)}")["object"]["sha"] != tip:
            raise Unproved("Default branch moved. Repeat the investigation.")

    side, entries = _inverse(tip, culprit)
    pulls = _paged(api, f"{root}/commits/{culprit}/pulls")
    merged = [pr for pr in pulls if pr["merged_at"] and pr["base"]["ref"] == branch]
    if len(merged) != 1 or merged[0]["merge_commit_sha"] != culprit or merged[0]["head"]["sha"] != side:
        raise Unproved("Expected one merged PR matching the culprit and its second parent.")
    pull = merged[0]["number"]
    subject = f"Revert #{pull} after repeated CI failure on {branch}"
    head = f"revert/{culprit}-{tip}"
    if head == branch:
        raise Unproved("The candidate branch must differ from the default branch.")
    base_tree = _git("rev-parse", f"{tip}^{{tree}}").decode("ascii").strip()
    check_tip()
    tree = api(f"{root}/git/trees", method="POST", body={"base_tree": base_tree, "tree": entries})
    commit = api(f"{root}/git/commits", method="POST", body={
        "message": f"{subject}\n\nThis reverts {culprit}.", "parents": [tip], "tree": tree["sha"],
    })
    check_tip()
    api(f"{root}/git/refs", method="POST", body={"ref": f"refs/heads/{head}", "sha": commit["sha"]})
    body = (f"Revert #{pull} (`{culprit}`) on `{tip}`. Tracks #{issue}.\n\n"
            "The device runs full PR checks on this exact head, including the failing test. "
            "Manual review is required if the device stops. Check the issue before intervening.")
    pr = api(f"{root}/pulls", method="POST", body={
        "base": branch, "head": head, "title": subject, "body": body, "draft": True,
    })
    try:
        if pr["base"]["sha"] != tip or pr["head"]["sha"] != commit["sha"] or not pr["draft"]:
            raise Unproved("The draft or its commits changed during publication.")
        check_tip()
    except Unproved:
        api(f"{root}/pulls/{pr['number']}", method="PATCH", body={"state": "closed"})
        raise
    return pr["number"], commit["sha"]
