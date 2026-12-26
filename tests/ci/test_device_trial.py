"""Rehearse the device trial offline with real merges and a suite that reads Git blobs."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from scripts.ci.revert_search import Unproved, search

WORKFLOW = ".github/workflows/ci.yml"
CI = "name: CI\n"
MIGRATIONS = "crates/storage/postgres/migrations/"


def git(*args: str) -> str:
    return subprocess.run(["git", *args], capture_output=True, text=True, check=True).stdout.strip()


def suite(sha: str, attempt: int = 1, *, outside: bool = False) -> str:
    """Produce the stand-in job's failure log without executing anything from the tree."""
    paths = git("ls-tree", "-r", "--name-only", sha).splitlines()
    changes = {
        path.removeprefix("changes/"): git("show", f"{sha}:{path}")
        for path in paths if path.startswith("changes/")
    }
    failed = [name for name, text in changes.items() if "always" in text]
    if attempt == 1 and any("once" in text for text in changes.values()):
        failed.append("once")
    if {"pair-one", "pair-two"} <= changes.keys():
        failed.append("pair")
    if outside:
        failed.append("outside")
    if any(path.startswith(MIGRATIONS) for path in paths):
        failed.append("migration")
    return "".join(f"FAILED tests/trial.py::{name}\n" for name in failed)


def commit(message: str, files: dict[str, str]) -> str:
    for name, text in files.items():
        path = Path(name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    git("add", "--all")
    git("commit", "-qm", message)
    return git("rev-parse", "HEAD")


@pytest.fixture
def green(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", "/dev/null")
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    git("init", "-q", "-b", "main")
    git("config", "user.name", "Trial")
    git("config", "user.email", "trial@example.invalid")
    sha = commit("green", {WORKFLOW: CI})
    assert suite(sha) == ""
    return sha


def merge_pulls(pulls: list[dict[str, str]], *, stacked: bool = False) -> list[str]:
    branches = []
    for index, files in enumerate(pulls):
        branch = f"pull-{index}"
        git("switch", "-qc", branch, "HEAD" if stacked and index else "main")
        commit(branch, files)
        branches.append(branch)
    git("switch", "-q", "main")
    merges = []
    for branch in branches:
        git("merge", "-q", "--no-ff", "-m", f"Merge {branch}", branch)
        merges.append(git("rev-parse", "HEAD"))
    return merges


def test_clean(green):
    [tip] = merge_pulls([{"changes/clean": "fine\n"}])
    assert suite(tip) == ""
    with pytest.raises(Unproved, match="Missing failure signature"):
        search(green, tip, suite, suite(tip))


def test_transient_failure(green):
    [tip] = merge_pulls([{"changes/once": "once\n"}])
    failure = suite(tip)
    assert failure == "FAILED tests/trial.py::once\n"
    assert suite(tip, 2) == ""
    with pytest.raises(Unproved, match="did not reproduce"):
        search(green, tip, lambda sha: suite(sha, 2), failure)


@pytest.mark.parametrize("pulls,bad,name", [
    pytest.param([{"changes/failure": "always\n"}], 0, "failure", id="failure"),
    pytest.param(
        [{f"changes/five-{i}": "always\n" if i == 2 else "fine\n"} for i in range(5)],
        2, "five-2", id="five",
    ),
    pytest.param(
        [
            {"changes/workflow-1": "fine\n"},
            {"changes/workflow-2": "always\n", WORKFLOW: CI + "# changed\n"},
            {"changes/workflow-3": "fine\n"},
        ],
        1, "workflow-2", id="workflow",
    ),
])
def test_single_culprit(green, pulls, bad, name):
    merges = merge_pulls(pulls)
    tip = merges[-1]
    failure = suite(tip)
    assert failure == suite(tip, 2) == f"FAILED tests/trial.py::{name}\n"
    culprit = search(green, tip, suite, failure)
    assert culprit == merges[bad]
    git("revert", "--no-edit", "-m", "1", culprit)
    assert suite("HEAD") == ""
    assert git("diff", "--name-only", tip, "HEAD").splitlines() == sorted(pulls[bad])


@pytest.mark.parametrize("pulls,reason,name", [
    pytest.param(
        [{"changes/pair-one": "fine\n"}, {"changes/between": "fine\n"}, {"changes/pair-two": "fine\n"}],
        "Several merges cause it together", "pair", id="pair",
    ),
    pytest.param(
        [{MIGRATIONS + "0001_trial.sql": "SELECT 1;\n"}],
        "store migration", "migration", id="migration",
    ),
])
def test_manual_repair(green, pulls, reason, name):
    tip = merge_pulls(pulls)[-1]
    failure = suite(tip)
    assert failure == suite(tip, 2) == f"FAILED tests/trial.py::{name}\n"
    with pytest.raises(Unproved, match=reason):
        search(green, tip, suite, failure)


def test_stacked_conflict(green):
    first, tip = merge_pulls(
        [{"changes/shared": "always 1\n"}, {"changes/shared": "always 2\n"}], stacked=True
    )
    failure = suite(tip)
    assert failure == suite(tip, 2) == suite(first) == "FAILED tests/trial.py::shared\n"
    with pytest.raises(Unproved, match="conflicts with other merges"):
        search(green, tip, suite, failure)


@pytest.mark.parametrize("pulls", [
    pytest.param([{"changes/outside": "fine\n"}], id="outside"),
    pytest.param([{f"changes/outside-{i}": "fine\n"} for i in range(3)], id="outside-several"),
])
def test_outside_failure(green, pulls):
    tip = merge_pulls(pulls)[-1]

    def probe(sha):
        return suite(sha, outside=True)

    failure = probe(tip)
    assert failure == suite(tip, 2, outside=True) == probe(green) == "FAILED tests/trial.py::outside\n"
    with pytest.raises(Unproved, match="not caused by a merge"):
        search(green, tip, probe, failure)


def test_two_independent_offending_merges(green):
    first, tip = merge_pulls([{"changes/one": "always\n"}, {"changes/two": "always\n"}])
    one = "FAILED tests/trial.py::one\n"
    two = "FAILED tests/trial.py::two\n"
    assert suite(first) == suite(f"{first}^2") == one
    assert suite(f"{tip}^2") == two
    failure = suite(tip)
    assert failure == suite(tip, 2) == one + two
    with pytest.raises(Unproved, match="multiple failure signatures"):
        search(green, tip, suite, failure)
