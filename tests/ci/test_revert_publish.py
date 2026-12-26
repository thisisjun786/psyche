"""Exercise publication against local Git history and a recording GitHub API."""

from pathlib import Path

import pytest

from scripts.ci.revert_publish import publish
from scripts.ci.revert_search import Unproved
from tests.ci.test_revert_search import git, merge


@pytest.fixture
def base(tmp_path, monkeypatch):
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("GIT_CONFIG_GLOBAL", "/dev/null")
    monkeypatch.setenv("GIT_CONFIG_NOSYSTEM", "1")
    git("init", "-q", "-b", "main")
    git("config", "user.name", "Trial")
    git("config", "user.email", "trial@example.invalid")
    Path("tool").write_text("original")
    Path("tool").chmod(0o755)
    Path("old").write_text("removed")
    git("add", "-A")
    git("commit", "-qm", "base")
    return git("rev-parse", "HEAD")


class Api:
    def __init__(self, culprit, tip):
        self.culprit = culprit
        self.tip = tip
        self.default = "main"
        self.pulls = [{"number": 42, "merged_at": "today", "base": {"ref": "main"},
                       "merge_commit_sha": culprit, "head": {"sha": git("rev-parse", culprit + "^2")}}]
        self.draft = {"number": 43, "draft": True, "head": {"sha": "inverse"}, "base": {"sha": tip}}
        self.writes = []

    def __call__(self, path, method="GET", body=None):
        assert path.startswith("repos/o/r")
        route = path.removeprefix("repos/o/r")
        if method == "GET":
            if not route:
                return {"default_branch": self.default}
            if route == "/git/ref/heads/main":
                return {"object": {"sha": self.tip}}
            assert route.startswith(f"/commits/{self.culprit}/pulls?per_page=100&page=")
            start = (int(route.split("=")[-1]) - 1) * 100
            return self.pulls[start:start + 100]
        self.writes.append((method, route, body))
        return {("POST", "/git/trees"): {"sha": "tree"}, ("POST", "/git/commits"): {"sha": "inverse"},
                ("POST", "/git/refs"): {}, ("POST", "/pulls"): self.draft, ("PATCH", "/pulls/43"): {}}[method, route]


@pytest.mark.parametrize("later", [False, True])
def test_restore_only_culprit_blobs_and_modes(base, later):
    git("switch", "-qc", "bad")
    Path("tool").write_text("changed")
    Path("tool").chmod(0o644)
    Path("old").rename("added")
    git("add", "-A")
    git("commit", "-qm", "bad")
    git("switch", "-q", "main")
    git("merge", "-q", "--no-ff", "-m", "merge bad", "bad")
    culprit = git("rev-parse", "HEAD")
    tip = merge(base, "other")[0] if later else culprit
    api = Api(culprit, tip)
    Path("tool").write_text("uncommitted")
    assert publish(api, "o/r", "main", tip, culprit, 9) == 43
    assert Path("tool").read_text() == "uncommitted" and git("rev-parse", "HEAD") == tip
    assert [(method, route) for method, route, _ in api.writes] == [
        ("POST", "/git/trees"), ("POST", "/git/commits"), ("POST", "/git/refs"), ("POST", "/pulls"),
    ]
    tree, commit, ref, pr = [body for _, _, body in api.writes]
    assert tree == {"base_tree": git("rev-parse", tip + "^{tree}"), "tree": [
        {"path": "added", "type": "blob", "mode": "100644", "sha": None},
        {"path": "old", "type": "blob", "mode": "100644", "sha": git("rev-parse", base + ":old")},
        {"path": "tool", "type": "blob", "mode": "100755", "sha": git("rev-parse", base + ":tool")},
    ]}
    assert commit["tree"] == "tree" and commit["parents"] == [tip]
    assert pr["draft"] and pr["base"] == "main" and pr["head"].startswith("revert/")
    assert ref == {"ref": "refs/heads/" + pr["head"], "sha": "inverse"}
    for text in ("#42", "#9", culprit, tip, "Manual review", "PR checks", "failing test"):
        assert text in pr["body"]


@pytest.mark.parametrize("path", ["nested/Migrations/001.sql", ".github/workflows/ci.yml"])
@pytest.mark.parametrize("rename", [False, True])
def test_protected_paths_including_rename_sources(base, path, rename):
    if rename:
        Path(path).parent.mkdir(parents=True)
        Path(path).write_text("existing")
        git("add", "-A")
        git("commit", "-qm", "existing")
        base = git("rev-parse", "HEAD")
    tip, _ = merge(base, "bad", path, rename=rename)
    api = Api(tip, tip)
    with pytest.raises(Unproved, match="migration|workflow"):
        publish(api, "o/r", "main", tip, tip, 9)
    assert not api.writes


def test_wrong_history_or_later_conflict(base):
    culprit, side = merge(base, "bad", "shared")
    tip, _ = merge(culprit, "later", "shared")
    api = Api(culprit, tip)
    for candidate in (base, side, culprit, "--all"):
        with pytest.raises(Unproved):
            publish(api, "o/r", "main", tip, candidate, 9)
    assert not api.writes


def test_requires_current_default_and_unique_matching_pull(base):
    tip, _ = merge(base, "bad")
    api = Api(tip, tip)
    pull = api.pulls[0]
    for pulls in ([], [dict(pull, merged_at=None)], [dict(pull, base={"ref": "dev"})],
                  [dict(pull, merge_commit_sha=base)], [dict(pull, head={"sha": base})],
                  [pull] + [dict(pull, merged_at=None)] * 99 + [dict(pull, number=44)]):
        api.pulls = pulls
        with pytest.raises(Unproved, match="merged PR"):
            publish(api, "o/r", "main", tip, tip, 9)
    api.pulls = [pull]
    for api.default, api.tip in (("dev", tip), ("main", base)):
        with pytest.raises(Unproved, match="moved"):
            publish(api, "o/r", "main", tip, tip, 9)
    assert not api.writes


@pytest.mark.parametrize("ref", ["head", "base"])
def test_close_draft_if_either_commit_moves(base, ref):
    tip, _ = merge(base, "bad")
    api = Api(tip, tip)
    api.draft[ref]["sha"] = base
    with pytest.raises(Unproved, match="changed"):
        publish(api, "o/r", "main", tip, tip, 9)
    assert api.writes[-1] == ("PATCH", "/pulls/43", {"state": "closed"})
