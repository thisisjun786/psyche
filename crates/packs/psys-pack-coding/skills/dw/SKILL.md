---
name: dw
disable-model-invocation: true
description: "Find out: research a question, a codebase or a design and explain it in plain words, without changing anything."
---
# Find out

Answer the person's question from the real source and explain it plainly. Change nothing.

## Workflow

1. Name the exact thing asked about: a behavior, a failure, a design choice or a comparison.
2. Read the source itself: code, logs, history, configuration and documents. A summary or your memory of a similar project is a lead, not a source.
3. Pick the reading that fits:
   - How it works: follow one real case from its entry point to its result.
   - Why it is built this way: read the commits, reviews and decision records. Quote what the authors wrote and mark your own inference.
   - Why it broke: list the possible causes, then look for the evidence that rules each one out.
   - Which one to choose: compare the options on what this project needs, with the source of each claim.
4. Check defaults as well as optional settings, flags and extensions before you say something is unsupported.
5. When the question spans separate areas and `delegate` is available, give each area to a `read_only` subagent with the question, the folder and the evidence to bring back. Open the lines they cite before you rely on them.
6. Answer in one or two sentences first. Then give the reasons, with `file:line` or a link where it helps. Prefer everyday words to jargon.

## Rules

- Do not edit files, start the implementation or run a command that changes state. When the person wants the change made, they can start it with `/dg`.
- Keep three things apart: what you read, what you infer and what you could not check.
- When a source cannot be opened, say which one and what it leaves open. Do not fill the gap with a guess.

## Before you answer

Each claim about the subject rests on something you opened, or carries its label. Nothing on disk changed.
