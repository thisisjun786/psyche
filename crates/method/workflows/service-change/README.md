# Service change

> [Larnax](../../README.md)

Change a running service, prove that it recovered, and roll it back when it did not. The [engine](../../src/service_change.rs) decides the order of steps and what counts as proof. The host performs every action.

| File | Contents |
| --- | --- |
| [`workflow.yaml`](workflow.yaml) | The reviewed workflow: tools, approval points and expected evidence |
| [`config.sample.yaml`](config.sample.yaml) | A host's targets, thresholds, spending limit, secret names, change and rollback plan, for a disposable service |

## Use it

1. Review the workflow and config together and store their `revision`. Pass that digest to `Plan::pin`. An edited file no longer matches it.
2. Implement `Host`. `observe` reads the real state of one target, `authorize` reads the permissions in force now, and `save` stores the record durably before it returns.
3. Call `Run::new` with who asked and why, then `execute`. Allow one active run per service. The call blocks while it waits.
4. Store `Run::evidence` in the result folder and let the core rerun [operations-health](../../skills/operations-health/SKILL.md) on the two health files.

If `execute` returns an error or the process dies, load the last saved record with `Run::resume` and call `execute` again. The record holds the texts it was pinned to, so files edited since then change nothing. Each step is observed first and runs only when its target is not in place.

## Results

| Outcome | Meaning |
| --- | --- |
| `changed` | Every target is in place and every check recovered within the limit. |
| `blocked` | This run applied nothing. The reason says what it needs. |
| `rolled_back` | The change did not hold. The baseline is back and healthy. |
| `rollback_blocked` | A rollback step lacked permission or budget, or its target's state could not be read. |
| `rollback_failed` | A rollback step did not take effect, or the restored service stayed unhealthy. |

The last two leave the service in need of attention. Once the cause is fixed, `execute` on the same run continues the rollback to the original baseline.

`health-after.json` says `rolled_back: true` as soon as a rollback has begun, so an interrupted rollback can never pass the independent check.

## Limits

- The host enforces permissions, isolation and spending again in its adapters. A declaration grants nothing.
- Redact secrets from every text the host returns, because the record keeps it.
- The last round of checks starts when the recovery limit is reached, and each check keeps its own timeout. A resumed run waits again from the start.
- An interrupted action counts as spent, because it may have run. A repeated rollback step that would pass the spending limit reaches `authorize` with `over_budget` set, so a person decides.
