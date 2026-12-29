"""Render the native check result and the same advisory paths as the Changes job."""

import json
import os
import re
import subprocess
from pathlib import Path

from scripts.ci.psyche_lanes import changed_files_from_git, classify

MARKER = "<!-- design-map-verify-card -->"


def card(sha, url, files, result):
    paths = classify(files).irreversible_paths
    status = "PASS" if result.returncode == 0 else "FAIL"
    detail = status
    counts = re.search(r"mechanisms (\d+) · pillars (\d+)", result.stdout)
    if not result.returncode and counts:
        detail += f" ({counts[1]} mechanisms, {counts[2]} pillars)"
    lines = [
        MARKER, f"### Verify Card — {status}", "",
        "| Check | Result |", "| --- | --- |",
        f"| Status | **{status}** |",
        f"| Commit | [`{sha[:12]}`]({url}) |",
        f"| Design Map | {detail} |",
        f"| Irreversible Paths | {len(paths)} touched" + (" (advisory)" if paths else "") + " |",
        "",
    ]
    if result.returncode:
        lines.extend(["#### Design Map Check Failures", ""])
        lines.extend(f"    {line}" for line in result.stderr.strip()[:8000].splitlines()[:26])
    if paths:
        lines.extend(["", "> [!WARNING]", "> **Irreversible paths touched (non-blocking review advisory):**"])
        lines.extend(f"> - `{repr(path)[1:-1]}`" for path in paths[:25])
        if len(paths) > 25:
            lines.append(f"> - ... and {len(paths) - 25} more")
    return "\n".join(lines) + f"\n\n[View workflow run]({url})\n"


def main():
    pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["pull_request"]
    files = changed_files_from_git(pr["base"]["sha"], "HEAD")
    if files is None:
        raise RuntimeError("Cannot identify changed files")
    result = subprocess.run(["cargo", "run", "--locked", "--quiet", "-p", "psyche-method",
                             "--bin", "psyche-design-map", "--", "check"], capture_output=True, text=True)
    url = "{GITHUB_SERVER_URL}/{GITHUB_REPOSITORY}/actions/runs/{GITHUB_RUN_ID}".format_map(os.environ)
    body = card(pr["head"]["sha"], url, files, result)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
        summary.write(body)
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print("body=" + json.dumps(body), file=output)
    return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
