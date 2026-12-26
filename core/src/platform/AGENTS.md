# Platform

Shared services that the domains and adapters use. A platform module reaches a domain only through that domain's code. Rules for all of `core/` are in [core/AGENTS.md](../../AGENTS.md).

## Structure

| Folder | Holds |
| --- | --- |
| `method-engine/src/platform/assets/` | Work kits, scenarios and workflow parts compiled into the binary, and agent skills read from disk |
| `crypto/` | Domain strings, the envelope for data at rest, hybrid signatures |
| `models/` | The model gateway client, prompt-cache accounting, the judge, account quotas |
| `process/` | Ending a process group with its descendants |
| `settings.rs`, `settings/switches.rs` | Settings revisions and switches that stay off after a restore |

## Where to look

| Task | Path |
| --- | --- |
| Change a call to the model gateway | `models/model/magpie.rs` |
| Change a call made by the World simulation | `models/model/world.rs` |
| Add a judge decision point | `models/judge/point.rs`, `models/judge/table.rs`, `models/judge/prompts/` |
| Find where a person's day begins | `day.rs` |

## Conventions

- **Events.** Take `events::LOCK` in the transaction before you insert into `public.events`. This keeps `seq` in commit order, so a reader never skips a row.
- **Days.** Use `day::person_day` for limits, usage and alerts by day. Clock times, such as a routine's schedule, do not move with it.
- **Outside text** goes to a model inside `quoted::block`, which marks it as data and escapes the fence.
- **A new judge point** needs a row in `TABLE`, a prompt file and a labelled set in `core/tests/fixtures/judge/`. The compiler checks the row order, and `models/judge/tests.rs` checks the set.
- **Judge failures.** When the judge is off, late or wrong in form, the point's default stands. A `Careful` point never becomes looser than its default.

## Anti-patterns

| Do not | Why |
| --- | --- |
| Call the gateway in a loop, or with tools | `scripts/ci/check_core_calls.py` fails. That work belongs to the agent runtime. |
| Change a string in `crypto/domain.rs` | Data made with it could no longer be opened or verified. Add a new version, and list it in `docs/core/crypto.md`, which a test compares. |
| Read a kit or scenario from disk at run time | Only the reviewed files in the build count. |
