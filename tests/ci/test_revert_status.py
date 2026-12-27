"""Exercise revert evidence and status writes without contacting GitHub."""

import unittest

from scripts.ci.revert_search import Unproved
from scripts.ci.revert_status import AUXILIARY_JOBS, mirror, verify

TIP, CULPRIT, SHA = "a" * 40, "b" * 40, "c" * 40
REF = f"revert/{CULPRIT}-{TIP}"
ROOT = "repos/o/r"
RUN = f"{ROOT}/actions/runs/42"
PAGE = f"{RUN}/attempts/1/jobs?per_page=100"
PR = f"{ROOT}/pulls/7"
COMMIT = f"{ROOT}/git/commits/{SHA}"
BASE = f"{ROOT}/git/ref/heads/main"
HEAD = f"{ROOT}/git/ref/heads/{REF}"
ARGS = ("o/r", "main", TIP, CULPRIT, 7, SHA, 42)


class Api:
    def __init__(self):
        bot = {"login": "github-actions[bot]", "id": 41898282}
        repo = {"full_name": "o/r"}
        names = ["Toolbox", "Checks", "Rust", "PostgreSQL seat"]
        names.extend(sorted(AUXILIARY_JOBS))
        self.jobs = [
            {"name": name, "id": i, "run_id": 42, "run_attempt": 1, "head_sha": SHA,
             "head_branch": REF, "status": "completed", "conclusion": "success"}
            for i, name in enumerate(names, 1)
        ]
        self.responses = {
            ROOT: {**repo, "default_branch": "main"},
            RUN: {"id": 42, "run_attempt": 1, "event": "workflow_dispatch", "path": ".github/workflows/ci.yml",
                  "head_branch": REF, "head_sha": SHA, "display_title": f"Full CI {SHA}",
                  "actor": bot.copy(), "triggering_actor": bot.copy(), "status": "completed",
                  "conclusion": "success", "repository": repo.copy(), "head_repository": repo.copy()},
            PAGE: {"total_count": len(self.jobs), "jobs": self.jobs},
            PR: {"number": 7, "state": "open", "user": bot.copy(),
                 "head": {"repo": repo.copy(), "ref": REF, "sha": SHA},
                 "base": {"repo": repo.copy(), "ref": "main", "sha": TIP}},
            COMMIT: {"sha": SHA, "parents": [{"sha": TIP}]},
            BASE: {"ref": "refs/heads/main", "object": {"sha": TIP, "type": "commit"}},
            HEAD: {"ref": f"refs/heads/{REF}", "object": {"sha": SHA, "type": "commit"}},
        }
        self.writes = []

    def __call__(self, path, method="GET", body=None):
        if method == "GET":
            return self.responses[path]
        self.writes.append((path, method, body))
        return {"id": len(self.writes)}


class RevertStatusTest(unittest.TestCase):
    def test_real_results(self):
        for rust in ("success", "failure"):
            with self.subTest(rust=rust):
                api = Api()
                api.responses[RUN]["conclusion"] = api.jobs[2]["conclusion"] = rust
                if rust == "failure":
                    next(j for j in api.jobs if j["name"] == "Rust workspace")["conclusion"] = "failure"
                results = {
                    "Checks": "success",
                    "Rust": rust,
                    "PostgreSQL seat": "success",
                    "Toolbox": "success",
                }
                self.assertEqual(verify(api, "o/r", REF, SHA, 42), results)
                self.assertFalse(api.writes)
                if rust == "failure":
                    with self.assertRaises(Unproved):
                        mirror(api, *ARGS)
                else:
                    self.assertIsNone(mirror(api, *ARGS))
                self.assertCountEqual(api.writes, [
                    (f"{ROOT}/statuses/{SHA}", "POST", {
                        "state": state, "context": name,
                        "target_url": "https://github.com/o/r/actions/runs/42/attempts/1",
                    }) for name, state in results.items()
                ])

    def test_full_dispatch_requires_every_worker_before_mirroring(self):
        for missing in AUXILIARY_JOBS:
            with self.subTest(missing=missing):
                api = Api()
                rows = [job for job in api.jobs if job["name"] != missing]
                api.responses[PAGE] = {"total_count": len(rows), "jobs": rows}
                with self.assertRaises(Unproved):
                    mirror(api, *ARGS)
                self.assertFalse(api.writes)

    def test_unrelated_failure_cannot_hide_a_false_green_summary(self):
        api = Api()
        api.responses[RUN]["conclusion"] = "failure"
        for job in api.jobs:
            if job["name"] in {"Checks", "PostgreSQL seat run"}:
                job["conclusion"] = "failure"
        with self.assertRaises(Unproved):
            mirror(api, *ARGS)
        self.assertFalse(api.writes)

    def test_auxiliary_fan_out_edge_cases_are_rejected(self):
        for case in ("missing_gate", "duplicate_aux", "skipped_aux", "cancelled_aux", "aux_failure_only"):
            with self.subTest(case=case):
                api = Api()
                if case == "missing_gate":
                    api.jobs = [j for j in api.jobs if j["name"] != "PostgreSQL seat"]
                    api.responses[PAGE] = {"total_count": len(api.jobs), "jobs": api.jobs}
                elif case == "duplicate_aux":
                    dup = dict(api.jobs[-1], id=99)
                    api.jobs.append(dup)
                    api.responses[PAGE] = {"total_count": len(api.jobs), "jobs": api.jobs}
                elif case == "skipped_aux":
                    next(j for j in api.jobs if j["name"] == "Rust kits (icarus)")["conclusion"] = "skipped"
                elif case == "cancelled_aux":
                    next(j for j in api.jobs if j["name"] == "PostgreSQL seat run")["conclusion"] = "cancelled"
                elif case == "aux_failure_only":
                    next(j for j in api.jobs if j["name"] == "Rust workspace")["conclusion"] = "failure"
                with self.assertRaises(Unproved):
                    mirror(api, *ARGS)
                self.assertFalse(api.writes)

    def test_unrelated_or_incomplete_evidence_never_writes(self):
        for path, fields, value in (
            (RUN, "id", 43), (RUN, "run_attempt", True), (RUN, "run_attempt", 2),
            (RUN, "event", "push"), (RUN, "path", ".github/workflows/other.yml"),
            (RUN, "head_branch", "main"), (RUN, "head_sha", TIP), (RUN, "display_title", f"Full CI {SHA} "),
            (RUN, "actor.login", "someone"), (RUN, "actor.id", 12), (RUN, "triggering_actor.id", 12),
            (RUN, "repository.full_name", "fork/r"), (RUN, "head_repository", None),
            (RUN, "status", "queued"), (RUN, "conclusion", "failure"),
            (PAGE, "total_count", 5), (PAGE, "total_count", True), (PAGE, "jobs", []), (PAGE, "jobs", [None] * 4),
            (PAGE, "jobs.2.id", 1), (PAGE, "jobs.2.id", True), (PAGE, "jobs.2.name", "Checks"),
            (PAGE, "jobs.2.name", "Other"), (PAGE, "jobs.2.run_id", 43), (PAGE, "jobs.2.run_attempt", 2),
            (PAGE, "jobs.2.head_sha", TIP), (PAGE, "jobs.2.head_branch", "main"),
            (PAGE, "jobs.2.status", "in_progress"), (PAGE, "jobs.2.conclusion", "skipped"),
            (PAGE, "jobs.2.conclusion", "cancelled"), (PAGE, "jobs.2.conclusion", None),
            (PAGE, "jobs.2.conclusion", "failure"),
            (PR, "number", 8), (PR, "state", "closed"), (PR, "user.login", "someone"), (PR, "user.id", 12),
            (PR, "head.repo.full_name", "fork/r"), (PR, "base.repo.full_name", "fork/r"),
            (PR, "head.ref", "revert/other"), (PR, "base.ref", "dev"),
            (PR, "head.sha", TIP), (PR, "base.sha", SHA), (ROOT, "default_branch", "dev"),
            (COMMIT, "sha", TIP), (COMMIT, "parents", []), (COMMIT, "parents.0.sha", CULPRIT),
            (COMMIT, "parents", [{"sha": TIP}, {"sha": CULPRIT}]),
            (BASE, "object.sha", SHA), (HEAD, "object.sha", TIP), (HEAD, "object.type", "tag"),
        ):
            with self.subTest(path=path, fields=fields, value=value):
                api = Api()
                row = api.responses[path]
                *keys, field = fields.split(".")
                for key in keys:
                    row = row[int(key) if key.isdigit() else key]
                row[field] = value
                with self.assertRaises(Unproved):
                    mirror(api, *ARGS)
                self.assertFalse(api.writes)

    def test_unavailable_evidence(self):
        for path in Api().responses:
            with self.subTest(path=path):
                api = Api()
                api.responses[path] = None
                with self.assertRaises(Unproved):
                    mirror(api, *ARGS)
                self.assertFalse(api.writes)

        def unavailable(path):
            raise TimeoutError

        with self.assertRaises(Unproved):
            verify(unavailable, "o/r", REF, SHA, 42)
