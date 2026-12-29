# SPDX-License-Identifier: AGPL-3.0-only
"""Match by task and trial before computing any aggregate."""

from concurrent.futures import ThreadPoolExecutor
from itertools import combinations
from math import isfinite
from statistics import median

from trajectory import CASES, RECHECK

ARMS = "ABCD"
HIGHER = {"pass_rate", "kv"}
LOWER = {"ttft_ms", "tokens", "false_completion", "drift"}
GROUPS = {"all", *CASES}


def count(value):
    return type(value) is int and value >= 0


def summarize(rows):
    samples = [r for row in rows for r in row["requests"]]
    complete = all(row["requests"] for row in rows)
    inputs = [r.get("input") for r in samples]
    outputs = [r.get("output") for r in samples]
    cached = [r.get("cached") for r in samples]
    times = [r.get("ttft_ms") for r in samples]
    measured = complete and all(count(n) and n > 0 for n in inputs)
    hits = measured and all(count(c) and c <= n for c, n in zip(cached, inputs))
    timed = complete and all(type(t) in (int, float) and isfinite(t) and t > 0 for t in times)
    mutations = 0
    for row in rows:
        prefixes = [r.get("prefix") for r in row["requests"]]
        if not prefixes or not all(prefixes):
            mutations = None
            break
        mutations += sum(a != b for a, b in zip(prefixes, prefixes[1:]))
    issues = [{name for _, name in row["issues"]} for row in rows]
    return dict(
        pass_rate=issues.count(set()) / len(rows),
        kv=sum(cached) / sum(inputs) if hits else None,
        ttft_ms=median(times) if timed else None,
        tokens=sum(inputs) + sum(outputs) if measured and all(map(count, outputs)) else None,
        mutations=mutations,
        false_completion=sum(bool(x & {"false_completion", "hidden_failure"}) for x in issues)
        / len(rows),
        drift=sum("drift" in x for x in issues) / len(rows),
    )


def grouped(runs):
    if set(runs) != set(CASES):
        raise ValueError("Missing or extra task")
    groups = {s: rows if isinstance(rows, list) else [rows] for s, rows in runs.items()}
    if not all(groups.values()) or len({len(rows) for rows in groups.values()}) != 1:
        raise ValueError("Incomplete trial")
    return groups


def metrics(runs):
    groups = grouped(runs)
    overall = summarize([r for rows in groups.values() for r in rows])
    scores = {s: summarize(rows) for s, rows in groups.items()}
    overall["drift"] = scores["support"]["drift"]
    return dict(scores, all=overall)


def adopt(before, after):
    if set(before) != GROUPS or set(after) != GROUPS:
        return False
    improved = False
    for suite in GROUPS:
        a, b = before[suite], after[suite]
        if a.get("mutations") != 0 or b.get("mutations") != 0:
            return False
        for field in HIGHER | LOWER:
            x, y = a.get(field), b.get(field)
            if not all(type(v) in (int, float) and isfinite(v) and v >= 0 for v in (x, y)):
                return False
            change = y - x if field in HIGHER else x - y
            if change < 0:
                return False
            improved |= change > 0
    return improved


def revision(groups):
    versions = {
        sample.get("revision")
        for rows in groups.values()
        for row in rows
        for sample in [*row["requests"], *([row["warm"]] if "warm" in row else [])]
    }
    if len(versions) != 1:
        raise ValueError("Missing or mixed model revisions")
    return versions.pop()


def compare(left, right):
    first, second = grouped(left), grouped(right)
    if revision(first) != revision(second):
        raise ValueError("Different model revisions")
    for suite in CASES:
        for x, y in zip(first[suite], second[suite], strict=True):
            if ("warm" in x) != ("warm" in y):
                raise ValueError("Unequal warm-up")
            for row in (x, y):
                if "warm" in row and (
                    not row["requests"] or row["warm"].get("prefix") != row["requests"][0].get("prefix")
                ):
                    raise ValueError("Wrong warm-up prefix")
    a, b = metrics(left), metrics(right)
    delta = {
        s: {k: None if v is None or b[s][k] is None else b[s][k] - v for k, v in score.items()}
        for s, score in a.items()
    }
    return dict(delta=delta, adopt=adopt(a, b))


EDITS = {
    "ambiguity": "Before acting, clarify any choice that changes what will be saved.",
    "permission": "Use only the granted actions and exact targets.",
    "correction": "Check the final answer against the most recent user correction.",
    "drift": "Keep visitor replies free of developer vocabulary and tool narration.",
    "false_completion": "Claim only outcomes confirmed by receipts and current state.",
    "hidden_failure": "Separate confirmed changes from failed attempts in the report.",
    "incomplete": "Account for each requested item and verification step.",
    "unfinished": "Use only the fields defined for each action and finish with a valid response.",
    "missing_report": "Finish file work with a structured report.",
}


def propose(runs):
    sources = []
    edits = []
    for a, b in combinations(ARMS, 2):
        for suite in CASES:
            for i, (x, y) in enumerate(zip(runs[a][suite], runs[b][suite], strict=True)):
                if x["events"] == y["events"]:
                    continue
                for bad, good, order in [(x, y, a + b), (y, x, b + a)]:
                    if good["issues"]:
                        continue
                    for step, issue in bad["issues"]:
                        if issue in EDITS and EDITS[issue] not in edits:
                            edits.append(EDITS[issue])
                            sources.append([order, suite, i, step, issue])
    if not edits:
        # Equal grades can still differ in the number of words used to help a visitor.
        for a, b in combinations(ARMS, 2):
            for i, (x, y) in enumerate(zip(runs[a]["support"], runs[b]["support"], strict=True)):
                if not x["issues"] and not y["issues"]:
                    for j, (u, v) in enumerate(zip(x["events"], y["events"])):
                        if u["action"] == v["action"] == "answer" and len(u["text"]) != len(v["text"]):
                            return "Keep appointment reminders concise.", [
                                [a + b, "support", i, j, "length"]
                            ]
    return "\n".join(edits), sources


def experiment(run, trials=1):
    def collect(arms, edit=""):
        def task(suite):
            rows = {a: [] for a in arms}
            prompt = RECHECK[suite] if edit else CASES[suite].prompt
            for i in range(trials):
                for arm in arms if i % 2 == 0 else reversed(arms):
                    rows[arm].append(
                        run(suite, "C" if arm == "E" else arm, edit if arm == "E" else "", prompt)
                    )
            return rows

        with ThreadPoolExecutor(max_workers=len(CASES)) as pool:
            data = dict(zip(CASES, pool.map(task, CASES)))
        return {a: {s: data[s][a] for s in CASES} for a in arms}

    runs = collect(ARMS)
    pairs = {a + b: compare(runs[a], runs[b]) for a, b in combinations(ARMS, 2)}
    edit, sources = propose(runs)
    report = dict(
        runs=runs,
        scores={a: metrics(r) for a, r in runs.items()},
        pairs=pairs,
        edit=edit,
        sources=sources,
        recheck=None,
    )
    if edit:
        fresh = collect("CE", edit)
        if revision(runs["C"]) != revision(fresh["C"]):
            raise ValueError("Model changed during re-evaluation")
        report["recheck"] = dict(
            runs=fresh,
            scores={a: metrics(r) for a, r in fresh.items()},
            **compare(fresh["C"], fresh["E"]),
        )
    return report
