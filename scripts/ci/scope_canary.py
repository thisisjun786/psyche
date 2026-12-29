"""Reclassify first-parent changes after a skippable lane fails on main."""

import json
import os
import subprocess
from itertools import count
from pathlib import Path

from scripts.ci.nightly_issue import _gh, _paged
from scripts.ci.psyche_lanes import changed_files_from_git, classify


def previous_green(api, repo, run):
    path = f"repos/{repo}/actions/workflows/{run['workflow_id']}/runs"
    # Bound long-delayed retries by the original run time. Runs in the
    # same second can still be newer, so compare run numbers as well.
    query = f"event=push&branch=main&status=success&created=%3C%3D{run['created_at']}"
    for page in count(1):
        rows = api(f"{path}?{query}&per_page=100&page={page}")["workflow_runs"]
        candidates = (r for r in rows if r["run_number"] < run["run_number"] and r.get("head_sha"))
        latest = max(candidates, key=lambda r: r["run_number"], default=None)
        if latest:
            return latest["head_sha"]
        if len(rows) < 100:
            return None


def commits(api, repo, run):
    failed = run["head_sha"]
    green = previous_green(api, repo, run)
    if not green or subprocess.run(["git", "merge-base", "--is-ancestor", green, failed]).returncode:
        return [failed]
    return subprocess.check_output(
        ["git", "rev-list", "--first-parent", f"{green}..{failed}"], text=True,
    ).splitlines()


def report(api, repo, run, lane):
    alerts = []
    revisions = commits(api, repo, run)
    for sha in revisions:
        # Use the very same diff and classifier as Changes, even when two
        # merges touched identical paths or branched before a lockfile change.
        files = changed_files_from_git(f"{sha}^1", sha)
        if files is None:
            raise ValueError(f"Cannot read first-parent diff for {sha}")
        if classify(files).outputs()[lane] != "false":
            continue
        try:
            pulls = api(f"repos/{repo}/commits/{sha}/pulls")
        except (subprocess.SubprocessError, ValueError):
            pulls = []
        pr = pulls[0]["number"] if pulls else None
        marker = f"<!-- design-map-scope-canary:{sha}:{lane} -->"
        label = f" (PR #{pr})" if pr else ""
        paths = [f"- `{repr(path)[1:-1]}`" for path in files[:25]]
        if len(files) > 25:
            paths.append(f"- ... and {len(files) - 25} more")
        body = "\n".join([
            marker, f"### Scope Canary Alert — missed lane `{lane}`", "",
            f"Commit `{sha[:12]}`{label} merged with `{lane}=false`. The lane subsequently failed on main.",
            "", f"Failed run: {run['html_url']}", "", f"#### Changed Paths ({len(files)})", *paths, "",
            f"Update the path classifier so changes to these paths run `{lane}` before merge.",
        ])
        alerts.append(body)
        if pr:
            endpoint = f"repos/{repo}/issues/{pr}/comments"
            if not any(marker in c["body"] for c in _paged(api, endpoint)):
                api(endpoint, method="POST", body={"body": body})
    return "\n\n---\n\n".join(alerts) or f"### Scope Canary — `{lane}`\n\nNo missed merges across {len(revisions)} commit(s)."


def main():
    run = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["workflow_run"]
    if (str(run["id"]) != os.environ["FAILED_RUN_ID"] or run["path"] != ".github/workflows/ci.yml"
            or run["event"] != "push" or run["head_branch"] != "main"
            or run["conclusion"] not in ("failure", "timed_out")):
        raise ValueError("Expected a failed CI push on main")
    summary = report(_gh, os.environ["GITHUB_REPOSITORY"], run, os.environ["FAILED_LANE"])
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
        print(summary, file=out)


if __name__ == "__main__":
    main()
