# SPDX-License-Identifier: AGPL-3.0-only
"""Independent h expectations and comparison of the two public-read runs."""
import hashlib
import json
import sys
from pathlib import Path

CASES = {"Q5": [0, 32, 36, 57], "Q10": [12, 16, 33, 57]}
INPUTS = {
    "answers.json": "47de74bd7657859fb09e5ba44f856304f823488d09f2086991b9eaa0e167c94a",
    "data.jsonl": "df2035a3b725217aa6ebe56beb47fb56670e75bb53f86a1ed2833c4ecc19991c",
    "params.json": "9326948db773e8710011b2acb741ef943e10d50d24fcd423c1e9a5709d77ae26",
    "qvec.f32": "6155947a75ef6ee961856fe1b8b9b406f5545033f9fde046be48177329b57068",
    "vec.f32": "aecca433a61b3571fb8a2b9c2c0694803ebdfbbfab12c90cad407fb978b136a5",
}
# Digests cover ordered answers and withdrawal previews.
STAGES = {
    "initial": ("rebuild", "a65e30ef5fbf86ef4fabb70c91e3273d264b30c97d141c4168cd68bca03681e9",
                "dddb74d549dbf33d8ed661ce3aaa7f17fc728b3f4653ca87e0ee1cb27b180595"),
    "redraw": ("redraw-rebuild", "5656a286c19a9b5dd0f073f83dc7f7c62ce926bdcac9e6b605ebd340580cb6d5",
               "07bc2883fa0c883c939b2f442c7609d248c95af137f4dfef2280a76adbdd4894"),
    "derived": ("derived-rebuild", "3df289d3ea0aabc6226d54d2505b4d2f24c7608f0967b0d4bae96cda91fd297f",
                "07bc2883fa0c883c939b2f442c7609d248c95af137f4dfef2280a76adbdd4894"),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def events(path, name):
    return [json.loads(line[len(name) + 1:]) for line in path.read_text().splitlines()
            if line.startswith(name + " ")]


class Fixture:
    def __init__(self, data):
        for name, expected in INPUTS.items():
            require(hashlib.sha256((data / name).read_bytes()).hexdigest() == expected,
                    f"unexpected h input {name}")
        rows = [json.loads(line) for line in (data / "data.jsonl").read_text().splitlines()]
        self.claims = {r["id"]: r for r in rows if r["t"] == "claim"}
        self.sources = {r["id"]: r for r in rows if r["t"] == "source"}
        self.withdrawn = [r["source"] for r in rows if r["t"] == "withdraw"]
        self.params = read(data / "params.json")
        self.answers = read(data / "answers.json")

    def ancestors(self, n):
        ids = {n}
        for parent in self.claims[n]["derived_from"]:
            ids.update(self.ancestors(parent))
        return ids

    def trace(self, n):
        pending = [s for k in self.ancestors(n) for s in self.claims[k]["evidence"]]
        seen = set()
        while pending:
            source = pending.pop()
            if source not in seen:
                seen.add(source)
                pending.extend(self.sources[source][key] for key in ("copy_of", "relay_of")
                               if self.sources[source][key] is not None)
        return sorted(seen)

    def before(self):
        # With every source present, every claim in h's acyclic graph stands.
        cases = []
        for q, indices in CASES.items():
            for i in indices:
                p = self.params[q][i]
                if q == "Q5":
                    expected = sorted(n for n, c in self.claims.items()
                                      if c["owner"] == p["owner"] and c["supersedes"] is not None
                                      and p["t1"] <= c["learned_at"] < p["t2"])
                else:
                    expected = self.trace(p["claim"])
                cases.append(dict(q=q, i=i, expected=expected, stored=self.answers[q][i]))
        return cases


def shared_ranking(row):
    # SHARED stores hierarchy rows separately. Keep every vote in counts.
    graph = sorted(row["counts"], key=lambda pair: (-pair[1], pair[0]))
    scores = {}
    for order in (row["seeds"], [claim for claim, _ in graph[:20]]):
        for rank, claim in enumerate(order, 1):
            scores[claim] = scores.get(claim, 0) + 1 / (60 + rank)
    return sorted(scores, key=lambda claim: (-scores[claim], claim))[:10]


def stage(fixture, folder, phase):
    rebuild, answers_hash, preview_hash = STAGES[phase]
    result = read(folder / f"{phase}.json")
    require(result == read(folder / f"{rebuild}.json"), f"{folder} {phase} rebuild changed")
    product = result["Q20"].pop("product")
    for log in (phase, rebuild):
        preview = events(folder / f"{log}.log", "PREVIEW")
        require(digest(preview) == preview_hash, f"{folder} {log} preview or redraw changed")
        shared = events(folder / f"{log}.log", "SHARED")
        require([r["probe"] for r in shared] == [p["v"] for p in fixture.params["Q20"]],
                f"{folder} {log} Q20 probe order changed")
        ranked = [shared_ranking(r) for r in shared]
        hits = sum(a == b for a, b in zip(ranked, fixture.answers["Q20"], strict=True))
        require(product == {"answers": ranked, "correct": hits},
                f"{folder} {log} Q20 product ranking disagrees with shared votes")
    # Check product order separately so the original h answer digests stay intact.
    expected = ("f4d1ae38b8c42ce97af291ce2303a3d16c801148dc3dc8c6009d2983d2f1e326"
                if phase == "initial" else
                "124bf6f0236ae56d54047c4ed68cb5666977506169848ee222c1573fd78046ef")
    require(digest(product["answers"]) == expected, f"{folder} {phase} product Q20 changed")
    raw = [sorted(set(v["fall"]) - set(v["redraw"])) for v in preview]
    original = result["Q12"].pop("product")
    correct = sum(a == b for a, b in zip(raw, fixture.answers["Q12"], strict=True))
    require(original == {"answers": raw, "correct": correct} and correct == 77,
            f"{folder} {phase} product Q12 changed")
    total = sum(r["correct"] for r in result.values())
    translated = result["Q12"]["correct"]
    print(f"{folder.name} {phase} Q12 product {correct}/99 | translated {translated}/99"
          f" | Q20 product {hits}/60 | translated {result['Q20']['correct']}/60"
          f" | Q12 substitution only {total-translated+correct}/1611 | h rules {total}/1611")
    if phase == "derived":
        for n in range(1, 23):
            if n not in (12, 20):
                row = result[f"Q{n}"]
                print(f"Q{n} {row['correct']}/{row['total']}")
        for q, row in result.items():
            for miss in row["wrong"]:
                print(f"{q}[{miss['i']}] expected {miss['expected']} actual {miss['actual']}")
        require({q: [m["i"] for m in r["wrong"]] for q, r in result.items() if r["wrong"]}
                == CASES, "exception set changed")
    require(digest(result) == answers_hash, f"{folder} {phase} ordered h report changed")
    return result


def table(fixture, folder, cases):
    log = folder / "initial.log"
    before = events(log, "BEFORE")
    require(len(before) == len(cases), f"{folder} missing pre-withdrawal queries")
    for row, case in zip(before, cases, strict=True):
        expected = dict(q=case["q"], i=case["i"], actual=case["expected"])
        require(row == expected, f"pre-withdrawal defect {folder}: {row} expected {expected}")
    print(f"{folder.name} pre-withdrawal 8/8")
    falls = events(log, "WITHDRAW")
    require([r["source"] for r in falls] == [f"source:{s}" for s in fixture.withdrawn],
            "withdrawal order changed")
    stages = [stage(fixture, folder, phase) for phase in STAGES]
    lines = [
        "| Case | Withdrawn sources | Fallen claims on this path | h | After withdrawal | After direct redraw | After derived redraw | Before withdrawal |",
        "| --- | --- | --- | --- | --- | --- | --- | --- |",
    ]
    for case, row in zip(cases, before, strict=True):
        q, i, stored = case["q"], case["i"], case["stored"]
        initial, direct, final = [r[q]["answers"][i] for r in stages]
        if q == "Q5":
            successor, = set(stored) - set(final)
            target = fixture.claims[successor]["supersedes"]
        else:
            target = fixture.params[q][i]["claim"]
        path = fixture.ancestors(target)
        removed = sorted(set(fixture.trace(target)).intersection(fixture.withdrawn))
        fallen = sorted({n for event in falls if int(event["source"].split(":")[1]) in removed
                         for n in event["claims"] if n in path})
        require(target in fallen, f"{q}[{i}] missing fall of {target}")
        note = ""
        if q == "Q5":
            note = f" ({fixture.claims[successor]['why']} link to {successor} lost)"
        values = [f"{q}[{i}]", removed, f"{fallen}{note}", stored, initial, direct, final, row["actual"]]
        lines.append("| " + " | ".join(map(str, values)) + " |")
    return "\n".join(lines) + "\n"


def main(data, out, action):
    fixture = Fixture(data)
    cases = fixture.before()
    if action == "prepare":
        for case in cases:
            print(f"{case['q']}[{case['i']}] before expected {case['expected']} stored {case['stored']}")
        (out / "expectations.json").write_text(json.dumps(cases, indent=2))
        return
    require(action == "verify" and read(out / "expectations.json") == cases,
            "independent expectations changed")
    file = table(fixture, out / "file", cases)
    postgres = table(fixture, out / "postgres", cases)
    require(file == postgres, "seat evidence differs")
    (out / "exceptions.md").write_text(file)
    print(file)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
