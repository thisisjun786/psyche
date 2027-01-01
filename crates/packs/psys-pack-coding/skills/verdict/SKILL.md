---
name: verdict
disable-model-invocation: true
description: "Judge variants, diffs or results item by item with keep, tweak, redo or cut, and turn each criticism into a rule."
---
# Verdict

Make work easy to judge, settle each item in one word, and apply every criticism everywhere it holds.

## Workflow

1. Line the items up with a number each, new ones apart from old ones. Open every item yourself first.
2. For code, get a cold read: `delegate` a `read_only` reviewer with the diff and the intended outcome, and nothing about your own opinion. Ask for defects, regressions and parts nobody asked for. Check each finding against the code.
3. Give each item one verdict:
   - `keep`: it works. Leave it untouched and say what made it work.
   - `tweak`: name the exact change.
   - `redo`: the approach is wrong. Start again from a different idea instead of patching it.
   - `cut`: nothing needs it.
4. The person's verdict overrides yours, and their latest one counts even when it reverses an earlier one.
5. Turn each criticism into a rule and look for every other place that breaks it.

## Rules

- Carry out verdicts only when the task allows changes. In a review, stop at the table.
- No apology and no defense. Answer a disputed point with a line of code or a run.
- After two rounds of fixes on one item, show the remaining tradeoff to the person.

## Reply

One table: item, verdict, evidence, next step. Then the new rules and where else they apply.
