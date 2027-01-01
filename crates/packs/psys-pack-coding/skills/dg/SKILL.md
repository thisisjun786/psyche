---
name: dg
disable-model-invocation: true
description: "Finish the goal: carry agreed work through to a checked result with playbooks, small working steps and subagents."
---
# Finish the goal

Take the agreed goal to its stopping point and prove the result. Do the work yourself instead of handing back steps.

## Workflow

1. Fix three things in a line each: the goal, where to stop, and the check that will show it works. Respect a stop such as "design only". For a one-line change, make it, check it and finish.
2. Match the task to a playbook in **devkit** and follow its steps. Read the project's own rules and the code around the change before you write.
3. Get the smallest version running end to end first. Then add one piece at a time and check each before the next. Commit or keep a clean point to return to where the project allows it.
4. Split only work that is truly separate. Give each part to a subagent with `delegate`:
   - `task`: the goal, the files it owns, the limits and what counts as done. It sees nothing of this conversation.
   - `mode`: `read_only` for a search or a review, `edit` for a change.
   - `folder` and `tools`: the narrowest that still fit the task.
   Two subagents never write the same file. They share this folder, so do coupled work yourself.
5. Read every change a subagent reports and run its check again. Its report is a lead, not proof.
6. Try to break the result before you call it done: bad input, an interrupted run, the second caller, the upgrade. Turn each defect you find into a test.
7. Cut what the goal did not need: unused helpers, options nobody asked for, traces of failed attempts.
8. Run the real thing one last time on the final state.

## Rules

- Decide reversible technical questions yourself and go on. Stop for the person only at something hard to undo, something that leaves this machine without their go, or a change to what they asked for.
- When two fixes built on the same idea fail, test the idea before a third.
- A design map card with an open gate is not ready to build. Take that point to the person first.

## Reply

Lead with what now works. Then what you ran and what it showed, and anything left unchecked. Never report a check you did not run.
