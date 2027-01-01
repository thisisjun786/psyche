---
name: evalcheck
disable-model-invocation: true
description: "Check whether an eval, benchmark, metric or test suite can grade itself, and name the fix for each leak. Read-only."
---
# Eval check

Decide whether outside truth can reach a measurement, or whether its parts only confirm each other. Change nothing.

## Workflow

1. Name the parts: what is measured, what scores it, who designed it and where the cases come from.
2. Ask the core question: could this score come out badly if the system were bad?
3. Test for each leak and report only the ones you can show:
   1. **Recall**: the answer was seen before the test.
   2. **Wrong baseline**: the comparison leaves the exploited signal in place, or changes two things at once.
   3. **Mutual agreement**: two parts vouch for each other and the agreement is reported as a score.
   4. **Tautology**: the scorer checks a rule it wrote itself.
   5. **Designer as judge**: only the author can reproduce the check.
   6. **Shared pool**: tuning cases and test cases come from one source with one bias.
   7. **Leading question**: the prompt or harness gives away the expected answer.
   8. **Test awareness**: the subject can tell that it is being tested.
4. Give the independent source of truth that would close each leak.
5. For a result that a costly decision rests on, `delegate` one `read_only` auditor with the design alone and compare its findings with yours.

## Rules

- Hiding the answers does not help when the way they were collected gives them away.
- No leak found means no leak found in what you read. Say what you did not see.

## Reply

Whether the number can be trusted and for what, then each leak with its evidence and its fix.
