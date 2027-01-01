"""Classify a PR's changed files into CI work lanes."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys

_COMPARE_CAP, _PULL_FILES_CAP = 300, 3000
_WIDE_PATHS = (".github/workflows/ci.yml", ".github/actions/")
_CI_SCRIPT_PATHS = (
    "tests/ci/", "scripts/ci/", ".github/",
    "scripts/dev/skill_reach.py", "scripts/dev/skill_reach_cases.json",
    "crates/storage/Cargo.toml", "crates/cognition/Cargo.toml",
)
_PACK_SKILL = re.compile(r"crates/packs/[^/]+/skills/")
# Standalone gate/maintenance scripts that core tests never run.
_CI_ONLY_SCRIPTS = frozenset({
    "scripts/ci/auto_revert.py",
    "scripts/ci/codex_review_gate.py",
    "scripts/ci/flaky_checks.py",
    "scripts/ci/nightly_issue.py",
})
_MODULE_READMES = frozenset({
    "apps/psyche-core/README.md",
    "crates/behavior/README.md",
    "crates/cognition/README.md",
    "contracts/README.md",
    "crates/method/README.md",
    "crates/storage/README.md",
    "crates/storage/postgres/migrations/README.md",
})
_LIBRARY_PATHS = ("crates/method/", "crates/packs/", "scripts/ci/check_library_tests.py", *_WIDE_PATHS)
RED_FIX_LABELS = frozenset({"dev-red-fix", "main-red-fix"})
_PLATFORM_PREFIXES = (
    *_WIDE_PATHS, "rust-toolchain.toml", ".cargo/", "Cargo.toml", "Cargo.lock",
    "crates/storage/Cargo.toml", "crates/cognition/Cargo.toml",
    # Only the macOS jobs write and read a test archive.
    ".config/",
)
_MACOS_NAME_TOKENS = ("macos", "darwin", "launchd", "keychain")
_RUST_PLATFORM_TOKENS = ("locale", "linux", "arm64", "aarch64", "platform")


def _is_plain_doc(path: str) -> bool:
    """Markdown or changelog text that Rust tests never read."""
    if path in _MODULE_READMES or path.startswith("changelog.d/"):
        return True
    if not path.endswith(".md"):
        return False
    return "/" not in path or path.startswith(("docs/", ".agents/"))


def _is_ci_only(path: str) -> bool:
    """Lint checks, merge-gate scripts, and CI unit tests that core tests never run."""
    if path.startswith("tests/ci/") or path in _CI_ONLY_SCRIPTS:
        return True
    if path in ("scripts/ci/check_library_tests.py", "scripts/ci/check_rust_fmt.py"):
        return False
    return path.startswith("scripts/ci/check_") and path.endswith((".py", ".sh"))


def _is_non_wide_github(path: str) -> bool:
    return path.startswith(".github/") and not path.startswith(_WIDE_PATHS)


def classify(files: list[str]) -> dict[str, bool]:
    files = [f.strip() for f in files if f.strip()]
    every = not files
    wide = every or any(f.startswith(_WIDE_PATHS) for f in files)
    return {
        "macos": wide,
        "arm64": wide,
        "ci_scripts": every or any(f.startswith(_CI_SCRIPT_PATHS) or _PACK_SKILL.match(f) for f in files),
        "core": every or any(
            not _is_plain_doc(f) and not _is_non_wide_github(f) and not _is_ci_only(f)
            for f in files
        ),
        "library": every or any(f.startswith(_LIBRARY_PATHS) and not _is_plain_doc(f) for f in files),
    }

def _platform_path(path: str) -> bool:
    if _is_plain_doc(path):
        return False
    if path.startswith(_PLATFORM_PREFIXES):
        return True
    name = path.lower()
    return any(t in name for t in _MACOS_NAME_TOKENS) or (
        path.startswith(("crates/storage/", "crates/cognition/")) and any(t in name for t in _RUST_PLATFORM_TOKENS)
    )


def platform_lane(files: list[str], *, red_fix: bool = False) -> bool:
    files = [f.strip() for f in files if f.strip()]
    return red_fix or not files or any(_platform_path(f) for f in files)

def _event_payload() -> dict:
    event_path = os.environ.get("GITHUB_EVENT_PATH")
    if not event_path:
        return {}
    try:
        with open(event_path, encoding="utf-8-sig") as fh:
            payload = json.load(fh)
    except (OSError, json.JSONDecodeError):
        return {}
    return payload if isinstance(payload, dict) else {}

def _pr_context() -> tuple[str, str | None]:
    payload = _event_payload()
    if number := (payload.get("pull_request") or {}).get("number"):
        pr = str(number)
    elif os.environ.get("EVENT_NAME") == "merge_group":
        name = str((payload.get("merge_group") or {}).get("head_ref") or "").rsplit("/", 1)[-1]
        parsed, sep, sha = name[3:].partition("-") if name.startswith("pr-") else ("", "", "")
        pr = parsed if sep and parsed.isdigit() and sha and all(c in "0123456789abcdef" for c in sha) else None
    else:
        pr = None
    return (os.environ.get("REPO") or os.environ.get("GITHUB_REPOSITORY") or ""), pr

def _gh_lines(*args: str) -> list[str] | None:
    try:
        completed = subprocess.run(["gh", *args], check=False, capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    return [line.strip() for line in completed.stdout.splitlines() if line.strip()]

def pull_request_changed_files() -> list[str]:
    """Fallback when compare API 404s on a fork force-push or hits its 300-file cap."""
    if os.environ.get("EVENT_NAME") != "pull_request":
        return []
    repo, pr = _pr_context()
    return (_gh_lines("api", "--paginate", f"repos/{repo}/pulls/{pr}/files", "--jq", ".[].filename") or []) if repo and pr else []

def pull_request_labels() -> list[str]:
    if os.environ.get("EVENT_NAME") not in ("pull_request", "merge_group"):
        return []
    repo, pr = _pr_context()
    if repo and pr and (live := _gh_lines("api", f"repos/{repo}/pulls/{pr}", "--jq", ".labels[].name")) is not None:
        return live
    labels = (_event_payload().get("pull_request") or {}).get("labels") or []
    return [label["name"] for label in labels if isinstance(label, dict) and label.get("name")]

def main() -> int:
    files = [f for f in sys.stdin.read().splitlines() if f.strip()]
    if len(files) >= _COMPARE_CAP:
        recovered = pull_request_changed_files()
        files = recovered if len(files) <= len(recovered) < _PULL_FILES_CAP else []
        print(f"compare API listed its cap of {_COMPARE_CAP} files; "
              f"{'classifying the ' + str(len(files)) + ' pull request files' if files else 'failing open'}",
              file=sys.stderr)
    elif not files and (recovered := pull_request_changed_files()):
        print(f"compare API returned no files; recovered {len(recovered)} path(s) from the pull request files endpoint", file=sys.stderr)
        files = recovered
    red_fix = not RED_FIX_LABELS.isdisjoint(pull_request_labels())
    lanes = classify(files)
    lanes["macos"] = lanes["arm64"] = platform_lane(files, red_fix=red_fix)
    lanes["dev_red_fix"] = red_fix
    out = "\n".join(f"{key}={str(value).lower()}" for key, value in lanes.items())
    if dest := os.environ.get("GITHUB_OUTPUT"):
        with open(dest, "a", encoding="utf-8") as fh:
            fh.write(out + "\n")
    print(out)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
