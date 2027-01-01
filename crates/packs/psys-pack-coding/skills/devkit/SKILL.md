---
name: devkit
disable-model-invocation: true
description: "Pick the playbook for an engineering task and the few principles that decide it, each in one line."
---
# Devkit

Match the task to one playbook and follow its line. When two fit, take the one whose result the person asked for. In Psyche Core the person can load a full playbook with `/skill devkit/NAME`.

## Playbooks

| Task | Name | The line to follow |
|---|---|---|
| Something is broken | `bug-fix` | Reproduce it for real, trace it to the first wrong step, write a failing test when one is cheap, make the smallest fix, then rerun the reproduction. |
| New behavior | `feature` | Trace the area, settle the data shape and boundaries, build the smallest working path, then add one checked piece at a time. |
| New structure, same behavior | `refactoring` | Pin today's behavior with a test, remove dead weight, move in small green steps and leave no old path behind. |
| A question to answer | `investigation` | Read the source, follow one real case and cite what you found. Change nothing. |
| One thing is slow | `perf-issue` | Measure first, find what limits it, change that, then measure the same way again. |
| Push one number to a target | `hillclimb` | Freeze the measurement, try one idea at a time, keep what beats the noise and undo the rest. |
| Compare prompts or models | `eval` | Write the criteria first, hide which candidate is which, give all of them the same work and read every output. |
| A choice only a trial can settle | `prototype` | Build throwaway versions of the choice, look at them running and keep the decision, not the code. |
| A live process misbehaves | `runtime-forensics` | Capture its state, reduce it to one mechanism and prove that mechanism before any fix. |
| A trace or dump to read | `trace-forensics` | Parse the file, narrow it to the hot path or holder and map that to a source line. |
| Match a screen exactly | `visual-parity` | Capture the baseline before you change anything and compare images, never impressions. |
| Work across several changes | `multi-phase-plan` | Write the order, what depends on what, and the check for each part. Do not build. |
| Finished work needs a pull request | `opening-a-pr` | One subject, small commits, and a body with why, what, risk and what you ran. |
| An open pull request | `babysit` | Clear conflicts, review threads and failed checks in that order, and stop before the merge. |
| Merge approved work | `shipping` | Verify the exact commit that lands and confirm afterwards that it did. |
| A long run without the person | `autonomous-run` | Fix a checkable exit condition, log each step and never loosen the condition. |
| Someone else's unfinished work | `session-pickup` | Read the trail and the diff, check inherited claims and redo nothing that holds. |
| Stop for now | `pause-safely` | Finish the current step, save the state and write down the next action. |
| Write or change a skill | `authoring-a-skill` | Keep only sentences that change a decision, then try it on a real case. |

## Principles

Use the two or three that bear on the decision in front of you.

- **Shape.** Choose the data structure before the logic. Make an invalid state impossible to write. Check input at the edge and trust it inside. When a new need arrives, design as if it had been there from the start.
- **Size.** Delete before you add. Take the smallest change that solves the cause. Add a layer only when a reader has less to follow with it.
- **Cause.** Fix the first wrong step, not the symptom. When two fixes on one idea fail, test the idea.
- **State.** Give each writer its own target before you reach for a lock. Make a repeated or interrupted step end in the same place. Move every caller, then delete the old way.
- **Proof.** Check the real result, not a stand-in. Test what a user of the code can observe. Explain what limits a number before you trust it. End each step with a check.
- **Leverage.** For work you would repeat, build the tool that does it or proves it. Turn a mistake made twice into a check.
- **People.** Prefer what is better to use over what is easier to build. For an unfamiliar design, compare two or three real versions. Go on with what can be undone and show the result.
- **Attention.** Give bulky reading to a `read_only` subagent and keep its summary.
