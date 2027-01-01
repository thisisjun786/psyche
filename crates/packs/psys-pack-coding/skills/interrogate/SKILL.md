---
name: interrogate
description: "Use for \"interrogate\", \"adversarial review\", \"multi-model review\", \"challenge this\", \"stress test this code\", \"find blind spots\", or \"tear this apart\". Adversaries try to break a change or design, and only findings proven by a run survive."
disable-model-invocation: true
---

# Interrogate

Adversaries try to break a change or a design. A finding survives only when a run proves it. Report the findings. Do not apply fixes.

## Frame

The scope is what the person names. Otherwise it is the branch diff from its merge base with the base branch, through the working tree. State the intent in one or two sentences, from the person's message, the commits, and the PR description. When the intent is unclear, take the likeliest reading and say so.

## Fan out

Start two to four subagents at once, each with one angle: wrong results, failure and recovery, concurrency, misuse at the boundary, or effects on callers outside the diff. Give a second model one of them when the person has named another. With a `delegate` tool, use `role: "adversary"` and `mode: "read_only"`, or a separate checkout for each when the host provides one. None of them sees this conversation, your opinion, or another adversary's findings. Put the scope with the diff or its files, the intent, and this brief in each task:

> Break this change. For each finding give a title, the input or state that triggers it, the path from there to the wrong result as `file:line`, and what the intent requires instead. When you can run code, prove it with a failing test or a repro script and include the exact command and its output. Leave out style, naming, structure, and risks that need a future change to matter. No findings is a valid result.

If a subagent returns nothing, go on without it and note the gap.

## Verify

Prove each finding yourself. Rerun its command, or turn its path into a failing test or script outside the project's files and run that. Keep a finding when the output shows the failure and the failure breaks the intent. When this session cannot run the proof, list the finding as unproven with the command that would settle it. Drop the rest. Merge findings that share a root cause.

Adversaries find different failures, so keep every proven finding, not one adversary's list. How many of them agree changes nothing.

## Output

- **Intent**: the restatement.
- **Findings**: for each proven finding, the command, its output, how it breaks the intent, and the adversaries that found it. Say "no verified findings" when none survive.
- **Unproven**: each open finding and the command that would settle it.
- **Dropped**: for each adversary, the count of dropped findings and why.
