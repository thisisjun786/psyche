"""Exercise rollback evidence on real merge graphs without running code from a commit."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from scripts.ci.revert_search import Unproved, search

FAILURE = "FAILED tests/trial.py::failure\n"


def git(*args: str) -> str:
    return subprocess.run(["git", *args], capture_output=True, text=True, check=True).stdout.strip()


@pytest.fixture(name="green")
def green_repo(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", "/dev/null")
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    git("init", "-q", "-b", "main")
    git("config", "user.name", "Trial")
    git("config", "user.email", "trial@example.invalid")
    Path("seed").write_text("seed\n")
    git("add", "seed")
    git("commit", "-qm", "green")
    return git("rev-parse", "HEAD")


def merge(base, branch, path=None, *, rename=False):
    git("switch", "-qc", branch, base)
    target = Path(path or branch)
    target.parent.mkdir(parents=True, exist_ok=True)
    if rename:
        target.rename("ordinary")
    else:
        target.write_text(branch + "\n")
    git("add", "-A")
    git("commit", "-qm", branch)
    side = git("rev-parse", "HEAD")
    git("switch", "-q", "main")
    git("merge", "-q", "--no-ff", "-m", "merge " + branch, branch)
    return git("rev-parse", "HEAD"), side


def test_five_independent_pulls(green):
    pulls = [merge(green, f"pull-{i}", f"changes/file-{i}") for i in range(5)]
    commits = [sha for sha, _ in pulls]
    seen = []

    def probe(sha):
        seen.append(sha)
        return FAILURE if "changes/file-2" in git("ls-tree", "-r", "--name-only", sha).splitlines() else ""

    Path("dirty").write_text("keep")
    git("add", "dirty")
    assert search(green, commits[-1], probe, FAILURE) == commits[2]
    assert seen[:6] == [green, *commits]
    assert seen.count(commits[2]) == 2
    assert pulls[2][1] in seen
    assert git("rev-parse", "HEAD") == commits[-1]
    assert git("status", "--porcelain") == "A  dirty"


@pytest.mark.parametrize("answers,reason", [
    ([FAILURE], "last green"),
    (["", "", ""], "did not reproduce"),
    (["", FAILURE, ""], "Unstable"),
    (["", FAILURE, FAILURE.rstrip()], "multiple"),
    (["", "", FAILURE, ""], "repeat"),
    (["", "", FAILURE, FAILURE, ""], "together"),
    (["", "", FAILURE, FAILURE, FAILURE + "other"], "differently"),
    (["", FAILURE, FAILURE, FAILURE, FAILURE, FAILURE], "later PR"),
])
def test_insufficient_evidence(green, answers, reason):
    merge(green, "one")
    tip, _ = merge(green, "two")
    responses = iter(answers)
    with pytest.raises(Unproved, match=reason):
        search(green, tip, lambda sha: next(responses), FAILURE)


def test_joint_failure_needs_both_pulls(green):
    merge(green, "one")
    merge(green, "between")
    tip, _ = merge(green, "two")

    def probe(sha):
        files = git("ls-tree", "--name-only", sha).splitlines()
        return FAILURE if {"one", "two"} <= set(files) else ""

    with pytest.raises(Unproved, match="together"):
        search(green, tip, probe, FAILURE)


@pytest.mark.parametrize("rename", [False, True])
def test_migration_anywhere_including_rename_source(green, rename):
    path = "nested/odd\nname/migrations/001.sql"
    if rename:
        Path(path).parent.mkdir(parents=True)
        Path(path).write_text("schema")
        git("add", "-A")
        git("commit", "-qm", "existing migration")
        green = git("rev-parse", "HEAD")
    tip, _ = merge(green, "migration", path, rename=rename)
    with pytest.raises(Unproved, match="migration"):
        search(green, tip, lambda sha: "" if sha == green else FAILURE, FAILURE)


@pytest.mark.parametrize("path,reason", [("shared", "conflicts"), ("different", "dependency")])
def test_stacked_pull(green, path, reason):
    _, side = merge(green, "one", "shared")
    tip, _ = merge(side, "two", path)
    with pytest.raises(Unproved, match=reason):
        search(green, tip, lambda sha: "" if sha == green else FAILURE, FAILURE)


def test_merge_only_edits(green):
    merge(green, "one")
    Path("extra").write_text("manual resolution")
    git("add", "extra")
    git("commit", "--amend", "--no-edit", "-q")
    with pytest.raises(Unproved, match="resolution"):
        search(green, git("rev-parse", "HEAD"), lambda sha: "" if sha == green else FAILURE, FAILURE)


def test_invalid_ranges_do_not_probe(green):
    tip, side = merge(green, "one")
    git("commit", "-qm", "direct", "--allow-empty")
    direct = git("rev-parse", "HEAD")
    for start, end in [(side, tip), (green, direct), (tip, green), (tip, tip), ("--all", tip), ("0" * 40, tip)]:
        with pytest.raises(Unproved):
            search(start, end, lambda sha: pytest.fail("invalid range"), FAILURE)
    with pytest.raises(Unproved, match="signature"):
        search(green, tip, lambda sha: pytest.fail("missing signature"), "")
