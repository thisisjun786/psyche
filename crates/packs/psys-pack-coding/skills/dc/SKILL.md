---
name: dc
disable-model-invocation: true
description: "Fact-check the work: audit a result, diff, benchmark or plan against evidence and give a blunt verdict. Fixes nothing."
---
# Fact-check the work

Judge a finished result by what it does. Do not fix it.

## Workflow

1. Open the thing itself: the diff, the running output, the log, the numbers. "It compiles" and an earlier report prove nothing.
2. State what it was meant to achieve, from the request, the commits or the design map card. Judge against that.
3. Pick the checks that fit and skip the rest:
   - A change: run it and its tests. Look for wrong results, lost data, races and callers the diff does not show.
   - A claim of done: look for stubs, swallowed errors, hidden fallbacks and tests that cannot fail.
   - A benchmark: find what limits the number, whether both sides ran the same work, and whether the score grades itself.
   - A plan: find the one assumption that sinks it, and the cheapest test of that assumption.
   - Several variants: compare them under neutral labels before you look at who made them.
4. For a wide or risky subject, give separate checks to `read_only` subagents with `delegate`. Pass each the subject and the intent, never your own suspicion of the answer.
5. Prove each finding by running it, or by naming the input and following it to the wrong result at `file:line`. Run a subagent's proof again yourself. Drop what you cannot support.
6. Give each item one verdict: keep, tweak, redo or cut.

## Rules

- Do not edit the subject, not even an obvious slip. You only read here. To run a test, a build or a trial change, give it to a subagent with `delegate` and `mode: edit`: it works in a disposable copy of the folder, and the original stays as it is. Name a check that even the copy cannot do as still open.
- Agreement between reviewers is not evidence. One proven defect outweighs any number of approvals.
- A clean result is a valid result. Do not pad it with style remarks.

## Reply

Verdict first, in one or two sentences. Then each finding with its evidence and its effect, worst first, and what you could not check. The person decides what to fix and can start with `/dg`.
