"""The PR gate waits for a matching bot verdict, including after a repair."""

import json

import pytest

from scripts.ci import review_gate as gate

HEAD = "a" * 40
REPO = {"full_name": "o/r"}
PR = {"number": 7, "user": {"login": "author"}, "base": {"repo": REPO},
      "head": {"ref": "work", "sha": HEAD, "repo": REPO}}
CURRENT = {"headRefOid": HEAD, "isDraft": False, "labels": {"nodes": []}}
DONE = {"commit_sha": HEAD, "status": "completed", "has_unresolved_findings": False}


def comment(review, stamp, user=gate.CODEX_BOT):
    body = json.dumps({"code_review": review})
    return {"user": {"login": user}, "updated_at": stamp, "body": f"<!-- codex-review-state:v1 {body} -->"}


def test_only_latest_bot_state_counts():
    first = comment(DONE, "2026-01-01")
    newer = comment(dict(DONE, status="failed"), "2026-01-02")
    forged = comment(DONE, "2026-01-03", "author")
    assert gate.latest_review([newer, first, forged]) == dict(DONE, status="failed")
    newer["body"] += "<!-- codex-review-state:v1 broken -->"
    assert gate.latest_review([first, newer, forged]) == {}


@pytest.mark.parametrize("review,expected", [
    ({}, "pending"), (dict(DONE, commit_sha="old"), "pending"),
    (dict(DONE, status="in_progress"), "pending"), (dict(DONE, status="failed"), "fail"),
    (dict(DONE, has_unresolved_findings=True), "fail"), (DONE, "pass"),
])
def test_current_head_verdict(review, expected):
    assert gate.judge(PR, CURRENT, 0, review)[0] == expected
    assert gate.judge(PR, dict(CURRENT, headRefOid="other"), 0, review)[0] == "fail"


def test_checks_threads_beyond_first_page(monkeypatch):
    def query(repo, query, **args):
        assert repo == "o/r" and args["number"] == 7
        more = "cursor" not in args
        threads = {"nodes": [{"isResolved": more}], "pageInfo": {"hasNextPage": more, "endCursor": "next"}}
        return {"pullRequest": dict(CURRENT, reviewThreads=threads)}

    monkeypatch.setattr(gate, "_gh_graphql", query)
    monkeypatch.setattr(gate, "_gh_list", lambda _: [comment(DONE, "2026-01-01")])
    assert gate.inspect("o/r", PR)[0] == "fail"


def thread(priority=2, reply="Declined: it would block ordinary pushes.", *, resolved=True, commit=HEAD, by="OWNER"):
    finding = {"author": {"login": "chatgpt-codex-connector"}, "authorAssociation": "NONE",
               "originalCommit": {"oid": commit}, "body": f"**![P{priority} Badge](https://img) Finding**"}
    replies = [{"author": {"login": "someone"}, "authorAssociation": by, "body": reply}] if reply else []
    return {"isResolved": resolved, "comments": {"nodes": [finding, *replies]}}


def inspect(monkeypatch, threads, *, flagged=True, body=""):
    listed = {"nodes": threads, "pageInfo": {"hasNextPage": False, "endCursor": None}}
    review = {"user": {"login": gate.CODEX_BOT}, "commit_id": HEAD, "body": body}
    state = comment(dict(DONE, has_unresolved_findings=flagged), "2026-01-01")
    monkeypatch.setattr(gate, "_gh_graphql", lambda *_, **__: {"pullRequest": dict(CURRENT, reviewThreads=listed)})
    monkeypatch.setattr(gate, "_gh_list", lambda path: [review] if "/reviews" in path else [state])
    return gate.inspect("o/r", PR)[0]


@pytest.mark.parametrize("threads", [
    [thread()], [thread(3), thread(2, by="COLLABORATOR")],
    [thread(), thread(1, "Fixed in abc1234.", commit="old")],
    [thread(commit="old")],
])
def test_a_resolved_decline_passes_without_a_new_commit(monkeypatch, threads):
    assert inspect(monkeypatch, threads) == "pass"


@pytest.mark.parametrize("threads", [
    [], [thread(resolved=False)], [thread(reply=None)], [thread(), thread(reply=None)],
    [thread(reply="Will not fix.")], [thread(reply="Declined:")], [thread(by="NONE")],
    [thread(0)], [thread(1)], [thread(1, commit="old")],
])
def test_an_unanswered_or_serious_finding_still_fails(monkeypatch, threads):
    assert inspect(monkeypatch, threads) == "fail"


def test_a_decline_cannot_cover_a_finding_in_the_review_body(monkeypatch):
    assert inspect(monkeypatch, [thread()], body="![P1 Badge](https://img) Leak") == "fail"


def test_a_cleared_verdict_needs_no_decline(monkeypatch):
    assert inspect(monkeypatch, [thread(reply="Fixed.")], flagged=False) == "pass"
    assert inspect(monkeypatch, [thread(resolved=False)], flagged=False) == "fail"


@pytest.mark.parametrize("branch", ["revert/one", "auto-revert/two"])
def test_only_same_repository_bot_repairs_bypass_review(branch):
    head = dict(PR["head"], ref=branch)
    repair = dict(PR, head=head, user={"login": "github-actions[bot]"})
    assert gate.judge(repair, CURRENT, 0, {})[0] == "pass"
    assert gate.judge(dict(PR, head=head), CURRENT, 0, {})[0] == "pending"
    fork = dict(head, repo={"full_name": "fork/r"})
    assert gate.judge(dict(repair, head=fork), CURRENT, 0, {})[0] == "pending"
    assert gate.judge(dict(repair, head=PR["head"]), CURRENT, 0, {})[0] == "pending"


def test_draft_and_explicit_bypass():
    assert gate.judge(PR, dict(CURRENT, isDraft=True), 0, {})[0] == "pass"
    labels = {"nodes": [{"name": "skip-review-gate"}]}
    assert gate.judge(PR, dict(CURRENT, labels=labels), 0, {})[0] == "pass"
