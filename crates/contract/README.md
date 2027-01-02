<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# A product's contract

`psys-contract` reads product defaults for the core that fills the **Core Slot**. Copy the
[Harbor example](example/) or start with just `product.yaml`.

A contract grants no tool and no permission. `features` lists what the
product can use. A person's later change wins over the contract, even
when the product reads the folder again. The host applies those changes.

| File | Contents |
| --- | --- |
| `product.yaml` | `format` (`unstable-1`), `name`, `made_for` and optional `features` (`feelings`, `world`, `code_mode`), `schemas`, [`feedback`](#learn-what-people-think), [`mcp_servers`](#external-tool-servers) and [`core`](#declare-a-core) |
| `agents/<id>.yaml` | One `AgentEntry` with optional `name`, `specialty`, `voice`, `personality`, `preferences`, `conduct`, `model`, `effort`, `color`, `kits` and the procedure fields below |
| `world.yaml` | A `Setting` with `setting` and optional `places`. Psyche Core shows it only while the `world` feature is on and Clotho is selected |
| [texts/every-agent.md](example/texts/every-agent.md) | Instructions for every agent of the product |
| [methods](example/methods/) | Optional `skills`, `kits` and `scenarios` folders. The reader returns their paths and leaves their contents alone. Psyche Core reads [`skills`](#skills-of-the-product) |

`Contract::read` takes the folder and the running version. It returns a
whole `Contract` or an `Unreadable` error with a `Fault` for each problem
it finds. The reader follows symbolic links and ignores a top-level
`README.md`.
It skips the example's leading licence notice in each Markdown text file.

- Unknown files, fields and features are errors. A field or feature that
  names a core duty is also an error. A contract cannot switch off a duty.
- Give each field a value or omit it if optional. Quote colors such as
  `"#1a6b8c"` because `#` starts a YAML comment.
- Leave `name` out for a character without one. An agent that declares
  `capabilities` or a procedure then goes by its ID. An empty `name` is an error.
- `conduct` is `work` for an agent that carries out tasks or `conversation` for
  one that talks as itself. Left out, `capabilities` or a procedure mean `work`.
  Declare `conversation` for a companion that also has `capabilities`. A goal
  with a procedure is still work.
- Use lowercase ASCII letters, digits, `-` and `_` in agent IDs.

## Declare a Core

The optional `core` block says what the Core is assembled from. The
[assembly kit](../kit/README.md#assemble-a-declared-core) turns it into a run.

```yaml
core:
  engines: {required: [atropos, lachesis], optional: [clotho]}
  behavior: [rules_and_intervention, mood_and_closeness]
  rhythm:
    check_ins: [{name: morning, every_hours: 24}]
  spaces:
    - {id: village, reality: fiction, protocol: turns, missed_time: skip}
    - {id: advice, reality: real, protocol: blind_round, missed_time: once, run: always_on}
    - id: lab
      reality: hypothetical
      protocol: blind_round
      missed_time: each
      run: when_open
      limit: {calls: 20, every_hours: 24}
      models: {mara: {model: gpt-6.3-astra, effort: medium}}
  links:
    - {from: advice, to: lab, asks: What would happen if we did this?}
```

- **`engines`**: without a required engine nothing starts, and a run stops when
  one is lost. An optional engine may be absent at assembly. Once attached it
  is needed like the others.
- **`behavior`**: any combination of `rules_and_intervention`,
  `self_preference_and_growth` and `mood_and_closeness`. They need `lachesis`.
  No kind of product decides them.
- **`rhythm`**: promises, deadlines and clear mistakes may always speak first.
  Anything else has to be a named check-in here, which needs `lachesis`.
- **`spaces`**: they need `clotho`. `reality` is `real`, `hypothetical` or `fiction` and never
  changes after the space is created. `protocol` is `observe`, `blind_round`,
  `turns` or `draft_critique_revise`. `on` is the starting switch. `withdrawal`
  is `keep` or `remove_derived`, and only a fictional space can keep what a withdrawn
  source left. `missed_time` is `skip`, `once` or `each`.
  - `run` is `always_on` or `when_open`. The engine has no default of its own.
  - `limit` is for a product that wants one: `calls`, `tokens` or both within `every_hours`.
    Without it nothing is counted against the space. A step that asks several members at once
    waits until all of its calls fit, and goes whole if it is larger than the limit itself.
  - `models` gives single members a model of their own. Everyone else has the one of the space.
- **`links`**: what one space comes to is a question for another. `asks` is that question.
  A link starts at a real space and leads to a real or hypothetical room. Links in a
  circle are refused.

`name`, `personality`, `voice` and `preferences` of an agent are where it
starts. What it grows into replaces them, and no field locks them.

[Psyche Core](../../apps/psyche-core/README.md#what-a-core-declaration-does) runs
all of this. Another core gets the same assembly from
[`psys_kit::core`](../kit/src/core.rs).

## Optional procedures for an agent

```yaml
name: Reviewer
capabilities: [writing, coding]
tools: [read, edit, shell, delegate]
conversation: {how: review, what: draft, capability: writing, tools: [read]}
goal: {how: work-on, what: code, capability: coding, tools: [read, edit, shell]}
worker: {kind: proofreader, capability: writing, tools: [read], instructions: Check the cited passages.}
```

The agent's `tools` limits the host inventory. Omit it to keep the inventory
or use `[]` to offer no tools. Each procedure needs a declared capability and
all its listed tools. [Themis](../method/README.md) checks these at startup.
Psyche Core refuses to start on a tool, method, target or kit that does not
exist and names it. A known tool that this session lacks only turns the
procedure off.
For example, a code procedure requires `coding`, `read`, `edit` and `shell`.
A product may add `instructions` to a workflow or define a worker kit with
its own kind and instructions. A worker receives only its kit's tools,
and `look_back` for its own shortened results.
If the kit cannot run, delegation stops.

## Packs of methods

```yaml
packs: [coding, general]
```

`packs` in `product.yaml` names the packs of skills, work kits and scenarios the
product uses, each once. Leave it out, or write `[]`, for none: the product then
has only [its own skills](#skills-of-the-product), and its conversations work as before. The official packs are
[`coding`](../packs/psys-pack-coding/README.md) and
[`general`](../packs/psys-pack-general/README.md). A core can be built with others,
so this crate checks only the form of a name. The core refuses to start on a pack
it does not have and names it. A pack grants no tool and changes no approval.

### Skills of the product

```text
methods/skills/berth/SKILL.md
methods/skills/berth/steps.yaml
```

Each folder holds one skill under its own name. `steps.yaml` is optional and gives
the steps of a goal that follows the skill. These skills need no pack. One with the
name of a skill of a pack replaces it, and a skill of the
[project](../../apps/psyche-core/README.md#use-a-reviewed-skill) replaces both. Psyche Core does not
read `methods/kits` and `methods/scenarios` yet and says so when it starts. Declare
kits in the agent's file.

## Kits for an agent that does several things

```yaml
name: Mara
conduct: conversation
kits:
  - code
  - research
  - kind: menu
    about: Plan the week's meals
    tools: [read]
    instructions: Ask about allergies first.
    effort: low
```

A name stands for a [kit](../method/KITS.md) of a pack the product chose. A mapping describes
a kit of the product's own and needs `kind`, `about` and `instructions`. Its
`effort` is `low`, `medium` or `high`. Psyche Core shows the model one line for
each kit and adds a kit's text only when a task calls for it. An agent with
`conduct: work`, no `conversation` procedure and one kit opens with that kit's
text instead. A kit whose tools the session lacks is not offered. An unknown
kit, tool or effort stops the start and is named.

## Product schemas

In `product.yaml`, each dedicated PostgreSQL schema has its own list of
migrations. Give one inline SQL statement per version, starting at 1.
Append new versions in order.

```yaml
schemas:
  product_harbor:
    - CREATE TABLE items (body text)
    - ALTER TABLE items ADD COLUMN title text
```

Omitting `schemas` gives an empty map. Each name must be unique, match
`^product_[a-z][a-z0-9_]*$` and fit in 63 bytes. Each list needs at least
one entry, and each entry must be a nonblank string.

The reader preserves the SQL without opening migration files or running it.
The host supplies a trusted product ID separately to storage. Psyche Core derives
the ID from the exact product name (including case) by prefixing the first 60
lowercase hexadecimal digits of its UTF-8 SHA-256 digest with `p_`. Keep the name
stable across upgrades. Core checks the full history even when the declaration
is empty and creates the tables on `psyche migrate`,
`psyche start` and restore. Storage
validates the SQL and adds the `seat bigint` and `source text` columns.

## Learn what people think

```yaml
feedback:
  signals: true
  explicit: true
```

- **`signals`** keeps what shows while people work, such as an approval, a correction or a
  check that passed. It is on unless you turn it off.
- **`explicit`** lets a person call an answer good or bad and say why in a few words. It is
  off unless you turn it on.

Leave the block out and the product runs as before. Both go to the
[training collection](../corpus/README.md), which no running agent reads.

## External tool servers

A product can name servers that offer tools over the Model Context Protocol:

```yaml
mcp_servers:
  charts:
    command: npx
    args: [-y, "@harbor/charts"]
    env: [CHARTS_KEY]
    about: Sea charts and depths
  mail:
    url: https://mail.example/mcp
    token_env: MAIL_TOKEN
    timeout_seconds: 30
```

Give each either a `command`, which is a program in `PATH` or an absolute path, or
the `url` of a Streamable HTTP endpoint. `env` and `token_env` name environment
variables. Never write a secret here. A name has up to 32 small letters, digits
and `-`. Without `timeout_seconds` a call may take two minutes.

The model looks up these tools with `find_tools` when it needs one, so many of
them do not enlarge the opening. Set `eager: true` for a few that nearly every
conversation uses. The core runs the command with the rights of the person's
account and asks the person before each call, as for any outward action. List tools
that change nothing in `read_only`, such as `read_only: [depth]`, by the names the
server gives them. They run without a question, also in plan mode and programs.

An agent whose `tools` limits the inventory has to name `find_tools` and
`call_tool`, or an eager tool as `charts__depth`.

## Version compatibility

The running version must be at least `made_for` and have the same major
version. For `0.x` the minor version must also match. Build metadata
after `+` does not affect the comparison.

For example, a contract made for `1.4.0` works with `1.5.0`. The reverse
fails, as do a contract made for `0.4.2` on `0.5.0` and one made for
`2.0.0` on `1.5.0`.

Use `Contract::for_startup` when the refusal may reach a public pipe.
It reports the supported format, the running version or an unknown feature or
conduct by name, and quotes nothing else from the product's files. Use `Contract::read` for detailed local validation.

## Rehearse a replacement

The product host runs `compatibility::Tested::rehearse` on disposable
copies with the same ordered work IDs. Compare the previous and proposed
builds, interrupt the candidate after its first effect, reopen it and
finally return to the old build for the last job. Report all durable
effects in order, including repeats. A missing receipt needs reconciliation
before any retry. Return `None` if the outcome is uncertain.

Keep the resulting `Tested` value for the active app, core and helper
builds. Call `assign` before giving a helper new work. Serialize each
`Assignment` with its pending job and remove it on settlement. After
a restart, restore it only from trusted host storage. When a helper
reconnects, check its authenticated identity, original versions and job
with `accepts_report`. The host still controls permission and commits.

## Place jobs on several computers

[`placement`](src/placement.rs) decides where a job runs. It has no network
and no clock, so a host feeds it what its workers report.

1. Each worker sends a `NodeReport` with its `NodeCapabilities`, its
   `NodePressure` and the jobs it holds. Pass it to `Roster::report`.
2. `Roster::offer` takes a job and its `Requirements` (system, processor, cores,
   memory, disk, graphics card, tags and a preferred computer). It answers
   `Placed::On` with a computer, which a host of the [hub](../fleet/README.md)
   passes on in `NewJob::node`, or `Placed::Waiting` with what each one lacks.
   `Unplaced::impossible` tells a job that no computer could ever run from
   one that waits for room.
3. `BestFit` is the default `PlacementPolicy`. The same reports always give the
   same answer. Supply another policy to choose differently.
4. On the worker, `Admission` closes at the high watermark and opens again only
   below the low one. If a worker refuses a job, call `refused`. Call
   `requeue` for a job that has to move and `start_waiting` when a report shows
   room. A job stays in the roster until `ended`.

[`outbound`](src/outbound.rs) names the addresses a job's programs may reach.
`OutboundPolicy::Unrestricted` is the default and changes nothing. The
[tools](../tools/README.md#outbound-gate) enforce the others.

`Parcel` in [`handoff`](src/handoff/parcel.rs) lists the code, files and session
state of a job that moves, with the notes of a handover.
[Storage](../storage/README.md#move-a-job-to-another-computer) packs and unpacks it.

## Hand work to another app

[`handoff`](src/handoff.rs) is the contract between two apps on the same
computer. It does not connect computers. That is the work of Psyche's
[hub and workers](../fleet/README.md). The module sends nothing, runs nothing and grants no
permission. The host moves the frames and saves the ledgers.

```text
Docs (Outbox)                         Sheets (Inbox)
Hello            <- both ->           Hello, then Link::open
add, send        -- offer ->          handle: waiting
                                      approve (its person), accept (its core)
inquire          <- running --        Sheets is now responsible
stop             -- stop ->           handle: stopping, then end to_stop
inquire          <- stopped --        after main_ended and every child_ended
hear, answer     <- finished --       finish
```

- `Link::open` refuses another contract version and names both versions.
  Pass it the app that the host authenticated, not the name a peer claims.
- `Request::pack` and `Report::pack` attach only the files you name. State the
  true origin of each `Item`. Memory, records, instructions and permissions
  are refused. The `Screen` gets every outgoing text, so have it look for
  private words that were quoted. It cannot recognize a paraphrase.
- A pending approval names an act that still needs a decision. The receiving
  app asks its own person and keeps its own permission checks.
- Save the ledger before acting on what a call returned. After a crash, an
  `Outbox` has to inquire before it sends again, and an `Inbox` lists open work
  in `to_check`. Neither starts anything twice. Never delete an `Inbox`
  entry, since a repeated request would then run again.
- Report `main_ended` and `child_ended` when the work has exited, not when
  you told it to. Until then the other app sees `stopping`.
- `Outbox::answer` gives the report once, to the current holder only, beside
  the original question and the goal that was handed over. The question itself
  is never sent.
- `Check::reuse` returns the earlier result only for the same target, version
  and environment.
