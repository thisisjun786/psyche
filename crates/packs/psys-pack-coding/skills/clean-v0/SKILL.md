---
name: clean-v0
disable-model-invocation: true
description: "Rewrite a file worn by many patches so it reads like a clean first version, with every rule and behavior kept."
---
# Clean first version

Make a much-patched file read as if it had been written once, today.

## Workflow

1. Read the whole file and the files that must agree with it.
2. Write down what it has to keep: rules, facts, links and behavior. For code, run its tests first and add one for any behavior they miss.
3. Remove what only history explains: notes about earlier versions, abandoned options, repeated points and comments on past fixes.
4. Move each lesson to the place it belonged from the start. Rewrite the passage instead of adding a clause.
5. Turn "what changed" into "what is true now", except in a changelog.
6. Read it as a stranger would, cut once more, then check links and run the tests again.

## Rules

- Everything on the list from step 2 survives. Report a claim without a source instead of deleting it.
- Edit the sections that exist before you create new ones.
- When nothing would improve, change nothing and say so.

## Reply

What noise is gone, what was kept, and the check that shows it.
