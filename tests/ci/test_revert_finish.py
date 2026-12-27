"""A workflow-token merge needs a second full CI run at its resulting commit."""

import pytest

from scripts.ci import revert_finish
from scripts.ci.revert_search import Unproved
from tests.ci.test_revert_status import ARGS, BASE, PR, ROOT, RUN, SHA, TIP, Api

MERGED = "d" * 40


class Finish(Api):
    def __init__(self, post="success"):
        super().__init__()
        self.responses[PR].update(draft=True, node_id="node", mergeable=True, mergeable_state="clean")
        self.post = post

    def __call__(self, path, method="GET", body=None):
        if method == "GET":
            return super().__call__(path)
        self.writes.append(path)
        if path == "graphql":
            assert body["variables"] == {"id": "node"}
            self.responses[PR]["draft"] = False
            return {"data": {"markPullRequestReadyForReview": {"pullRequest": {"id": "node", "isDraft": False}}}}
        if path == PR + "/merge":
            assert method == "PUT" and body == {"sha": SHA, "merge_method": "merge"}
            self.responses[BASE]["object"]["sha"] = MERGED
            return {"merged": True, "sha": MERGED}
        assert path == ROOT + "/actions/workflows/ci.yml/dispatches"
        assert body == {"ref": "main", "inputs": {"only": "all", "target": ""}, "return_run_details": True}
        followup = RUN.removesuffix("42") + "43"
        self.responses[followup] = dict(self.responses[RUN], id=43, head_branch="main", head_sha=MERGED,
                                        display_title=f"Full CI {MERGED}", conclusion=self.post)
        jobs = [dict(job, run_id=43, head_sha=MERGED, head_branch="main") for job in self.jobs]
        jobs[1]["conclusion"] = self.post
        self.responses[followup + "/attempts/1/jobs?per_page=100"] = {"total_count": len(jobs), "jobs": jobs}
        return {"workflow_run_id": 43}


@pytest.mark.parametrize("outcome", ["success", "failure"])
def test_followup_is_required(outcome):
    api = Finish(outcome)
    if outcome == "failure":
        with pytest.raises(Unproved, match="Repair merged"):
            revert_finish.merge(api, *ARGS)
    else:
        assert revert_finish.merge(api, *ARGS) == (MERGED, 43)
    assert api.writes == ["graphql", PR + "/merge", ROOT + "/actions/workflows/ci.yml/dispatches"]


def test_an_unfinished_optional_check_does_not_stop_the_merge(monkeypatch):
    monkeypatch.setattr(revert_finish.time, "sleep", lambda _: None)
    # GitHub adds a run that waits for approval to every pull request of the bot, so the state never becomes clean.
    api = Finish()
    api.responses[PR]["mergeable_state"] = "unstable"
    assert revert_finish.merge(api, *ARGS) == (MERGED, 43)


@pytest.mark.parametrize("change", ["head", "actor", "tip", "blocked", "cancelled"])
def test_drift_and_unmet_rules_stop_merge(change, monkeypatch):
    api = Finish()
    monkeypatch.setattr(revert_finish.time, "sleep", lambda _: None)
    if change == "head":
        api.responses[PR]["head"]["sha"] = TIP
    elif change == "actor":
        api.responses[PR]["user"]["id"] = 17
    elif change == "tip":
        api.responses[BASE]["object"]["sha"] = MERGED
    elif change == "blocked":
        api.responses[PR]["mergeable_state"] = "blocked"
    else:
        api.jobs[1]["conclusion"] = "cancelled"
    with pytest.raises(Unproved):
        revert_finish.merge(api, *ARGS)
    assert PR + "/merge" not in api.writes
