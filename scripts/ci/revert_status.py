"""Bind full CI results to the exact commit of a bot's revert PR."""

import re
import subprocess
from urllib.parse import quote

from scripts.ci.nightly_issue import Api
from scripts.ci.revert_search import Unproved

JOBS = ("Checks", "Rust", "PostgreSQL seat", "Toolbox")
# Push and dispatch keep the original name for the first partition.
# A retry must identify the same partition, not just the same summary.
RUST_LANES = {
    "rust-workspace": ("Rust workspace", "Rust"),
    **{f"rust-workspace:{n}": (f"Rust workspace ({n}/4)", "Rust") for n in (2, 3, 4)},
    "rust-umbrella": ("Rust umbrella", "Rust"),
    "rust-kits-icarus": ("Rust kits (icarus)", "Rust"),
    "rust-kits-storage": ("Rust kits (storage)", "Rust"),
    "postgres-seat-run": ("PostgreSQL seat run", "PostgreSQL seat"),
    **{f"postgres-seat-run:{n}": (f"PostgreSQL seat run ({n}/3)", "PostgreSQL seat") for n in (2, 3)},
    "postgres-update-run": ("PostgreSQL update run", "PostgreSQL seat"),
}
AUXILIARY_JOBS = frozenset({"Changes"} | {name for name, _ in RUST_LANES.values()})
BOT = {"login": "github-actions[bot]", "id": 41898282}
SHA = re.compile("[0-9a-f]{40}")


def failed_jobs(jobs: list[dict]) -> set[str]:
    """Count a summary failure only when no failed lane explains it."""
    failed = {job["name"] for job in jobs if job["conclusion"] == "failure"}
    summaries = {gate for name, gate in RUST_LANES.values() if name in failed}
    timeouts = {job["name"] for job in jobs if job["conclusion"] == "timed_out"}
    return (failed - summaries) | timeouts


def _positive(value: object) -> bool:
    return type(value) is int and value > 0


def _request(api: Api, path: str, **kwargs) -> dict:
    try:
        answer = api(path, **kwargs)
    except (OSError, subprocess.SubprocessError, ValueError, RuntimeError) as error:
        raise Unproved(f"GitHub request failed for {path}.") from error
    if not isinstance(answer, dict):
        raise Unproved(f"Missing GitHub response for {path}.")
    return answer


def _require(row: object, **fields) -> None:
    if not isinstance(row, dict):
        raise Unproved("Missing GitHub identity.")
    for key, expected in fields.items():
        value = row.get(key)
        if isinstance(expected, dict):
            _require(value, **expected)
        elif type(value) is not type(expected) or value != expected:
            raise Unproved(f"Unexpected GitHub field {key}.")


def verify(api: Api, repo: str, ref: str, sha: str, run_id: int) -> dict[str, str]:
    """Return definitive job conclusions only for the first attempt of a full dispatch."""
    if (not isinstance(repo, str) or not re.fullmatch(r"[\w-]+/[\w-][\w.-]*", repo, re.ASCII)
            or not isinstance(ref, str) or not ref or not isinstance(sha, str)
            or not SHA.fullmatch(sha) or not _positive(run_id)):
        raise Unproved("Supply the repository, branch, full SHA and dispatch run ID.")
    path = f"repos/{repo}/actions/runs/{run_id}"
    run = _request(api, path)
    repository = {"full_name": repo}
    _require(run, id=run_id, run_attempt=1, event="workflow_dispatch", path=".github/workflows/ci.yml",
             repository=repository, head_repository=repository, actor=BOT, head_branch=ref, head_sha=sha,
             display_title=f"Full CI {sha}", status="completed")
    if "triggering_actor" in run:
        _require(run["triggering_actor"], **BOT)

    page = _request(api, f"{path}/attempts/1/jobs?per_page=100")
    jobs = page.get("jobs")
    total_count = page.get("total_count")
    if (not isinstance(jobs, list) or type(total_count) is not int
            or total_count != len(jobs)):
        raise Unproved("Incomplete CI job list.")
    results = {}
    auxiliary = {}
    ids = set()
    for job in jobs:
        _require(job, run_id=run_id, run_attempt=1, head_sha=sha, status="completed")
        if "head_branch" in job:
            _require(job, head_branch=ref)
        name, identity, result = job.get("name"), job.get("id"), job.get("conclusion")
        if not _positive(identity) or identity in ids or result not in ("success", "failure"):
            raise Unproved("Missing, duplicate or inconclusive CI job.")
        ids.add(identity)
        if name in JOBS:
            if name in results:
                raise Unproved("Missing, duplicate or inconclusive CI job.")
            results[name] = result
        elif name in AUXILIARY_JOBS:
            if name in auxiliary:
                raise Unproved("Missing, duplicate or inconclusive CI job.")
            auxiliary[name] = result
        else:
            raise Unproved("Missing, duplicate or inconclusive CI job.")
    if set(results) != set(JOBS) or set(auxiliary) != AUXILIARY_JOBS:
        raise Unproved("Incomplete CI job list.")
    for name, gate in RUST_LANES.values():
        if results[gate] == "success" and (auxiliary["Changes"] != "success" or auxiliary[name] != "success"):
            raise Unproved(f"{gate} passed without successful prerequisites.")
    _require(run, conclusion="failure" if "failure" in results.values() else "success")
    return results


def mirror(api: Api, repo: str, branch: str, tip: str, culprit: str, number: int,
           sha: str, run_id: int) -> None:
    """Post the required gate statuses to the verified SHA, then report any failed job."""
    if (not _positive(number) or not isinstance(branch, str) or not branch or ".." in branch
            or not all(isinstance(s, str) and SHA.fullmatch(s) for s in (tip, culprit))):
        raise Unproved("Supply a PR number, base branch and full commit IDs.")
    ref = f"revert/{culprit}-{tip}"
    if branch == ref or tip == sha:
        raise Unproved("Expected a distinct revert branch and commit.")
    results = verify(api, repo, ref, sha, run_id)
    root = f"repos/{repo}"
    commit = _request(api, f"{root}/git/commits/{sha}")
    _require(commit, sha=sha)
    parents = commit.get("parents")
    if not isinstance(parents, list) or len(parents) != 1:
        raise Unproved("Expected one parent for the revert.")
    _require(parents[0], sha=tip)

    repository = {"full_name": repo}
    _require(_request(api, root), default_branch=branch, **repository)
    pr = _request(api, f"{root}/pulls/{number}")
    _require(pr, number=number, state="open", user=BOT,
             base={"repo": repository, "ref": branch, "sha": tip},
             head={"repo": repository, "ref": ref, "sha": sha})
    # PR metadata can lag behind pushes. Check both refs before writing by immutable SHA.
    for name, expected in ((branch, tip), (ref, sha)):
        live = _request(api, f"{root}/git/ref/heads/{quote(name)}")
        _require(live, ref=f"refs/heads/{name}", object={"type": "commit", "sha": expected})

    url = f"https://github.com/{repo}/actions/runs/{run_id}/attempts/1"
    for name in JOBS:
        _request(api, f"{root}/statuses/{sha}", method="POST", body={
            "context": name, "state": results[name], "target_url": url,
        })
    if "failure" in results.values():
        raise Unproved(f"Full CI failed. Review {url}.")
