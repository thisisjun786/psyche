# 0012. Moirai knows, Pieria acts, Cradle hosts spaces, and one ledger keeps all three

**Accepted as checkpoint 1, not built** · 2027-01-01 · [Decision index](README.md) · Partially supersedes [0005](0005-psyche-proposes-core-commits.md) and amends [0006](0006-lina-is-built-on-psyche.md)

This record saves what the owner has settled so far. The design dialogue is still running, and [some questions are open](#still-open). Do not refactor code from this record until they close.

## The choice

A person tells a companion that work has worn them out. The next day the companion should know why, sound a little gentler and still deliver the report on time. A coding agent on the same engines should learn "write commits in English" and never have a mood at all. Which engine holds what?

| Engine | The question it answers | What it owns |
| --- | --- | --- |
| Moirai | What do I know? | Facts, past experience and the exact words, what other people like, the factual history of a relationship, when something was true, its source, corrections and what was forgotten |
| Pieria | How do I judge and act now? | Rules and habits, when to speak or stay silent, reporting and tone. For a companion also persona, its own tastes, mood, closeness, forms of address and growth |
| Cradle | What happens around me? | Shared spaces where agents meet, consult or watch for change, and the events in them |

Moirai holds no mood, closeness, taste of the agent itself or command about conduct. **Pieria is the only voice**: conversation, talk inside a space and notifications all pass through it. The Core still commits every record ([0005](0005-psyche-proposes-core-commits.md)).

**Core** is the word for whatever attaches the engines, whether Psyche Core or a product's own.

## Engines are required or optional when a Core is assembled

A Core declares which engines it requires. If a required engine is missing or cannot recover, the run stops cleanly, with no reduced mode. This is not a switch to flip while running. The one explicit switch is for a virtual world, and turning it off leaves work, memory and identity as they were.

## Feeling never reaches work

Mood and closeness show only in how an agent speaks, never as a number on a screen. They cannot change a judgment about work, a promise, a task rule, quality or a deadline. Pieria therefore returns two types, `Rules` and `Voice`, and whatever judges work accepts only `Rules`.

## Cradle hosts many spaces

Cradle becomes a thin kernel, and a Core attaches the spaces and rules it needs. A village is one theme. A room where agents advise on real work is another.

- **Each space has its own settings:** `reality: real | fiction`, fixed when it is created, its own switch, a withdrawal policy and a policy for missed time. Turning the village off leaves an advisory room running.
- **Withdrawal follows the space.** An event in a fictional space stays and names its influences only as `basis`. In a work or creative room, a summary derived from a deleted source goes with it.
- **Four protocols:** `observe` notices change without calling a model, `blind_round` collects independent opinions and compares their evidence, `turns` runs a dialogue, and `draft_critique_revise` lets each author revise a private draft after critique.
- **Cradle has no persona of its own.** Its `character`, `voice`, `manner`, `stance` and `mood_shift` go away. A scene reads Pieria and Moirai once at its start and updates them once at its end.
- **Agreement in a space is a proposal.** Icarus runs tools, Larnax holds fixed verification procedures, the shared scheduler keeps time, and the Core owns goals, permission and final approval.

One advisory room comes first. The kernel is generalized only if that room beats a single strong model at equal cost.

## One ledger, three views

`psyche_seat` stays the only canonical ledger. Each engine gets its own schema that can be dropped and rebuilt from it: `psyche_recall`, `psyche_pieria` and `psyche_cradle`.

- No SQL joins these three schemas. One `PROJECTIONS` list names them, so backup skips them and restore rebuilds them. A file-based seat keeps the same views in memory.
- **Read freely, decide in your own domain.** Through the Core, an engine may read another's conclusions as hints when it judges. It writes only its own domain, and marks the hint as `basis`, never as `made_from`, so no cycle of derivation can form.
- **An approved rule is its own record** with its text, scope and version. It does not vanish when the correction that prompted it is forgotten.
- **Mood and closeness are stored as changes** with the version of the decay rule, and computed when read. Cradle's initial setting, `life_setting`, is in the ledger too.
- **An outward promise is delivered through `Ledger::dispatch`**, whose receipts survive a restore. An older backup cannot send it twice.

Ownership has four scopes:

| Record | Scope |
| --- | --- |
| Conversation and tone | Product, user, agent |
| Work rules | Product, user, project, in one stream the project's agents share |
| How often to reach out first | Product, user |
| Closeness and address | Product, user, observer, target, including agent to agent |

## How rules behave

1. A taste stays in Moirai. When it keeps coming back, Pieria asks once whether to make it a rule.
2. Conversation and tone rules hold in every project. Work rules hold in their project, and so does an unclear one.
3. Tone, address and relationship rules belong to one agent. Agents in a project share its work rules. An unclear rule stays with one agent.
4. The initial persona is a starting point and is never locked against growth. A clear request applies at once. Only an ambiguous conflict between rules is asked about, once.
5. A spoken promise with a clear time is scheduled by itself and is easy to cancel. Pieria never holds back a direct schedule or a promised report.
6. "Forget this" gets no cascade engine for mood and closeness. The model has plain tools for memory, mood and closeness, and tidies up with judgment. [0001](0001-forget-originals-keep-later-understanding.md) still removes the original and its direct copies.

## Alternatives

**Leave mood and closeness in Moirai.** Nothing would move. But the memory engine would mix what it knows with how the agent feels, and Pieria would be a thin shell.

**Keep Cradle for fiction only.** It would stay simple. Every product that needs a room for advice or review would then build its own.

**Give each engine its own database.** Isolation would be complete. Backup, restore and withdrawal would have to agree across three stores.

**Let engines read only the originals.** They would be independent, but each would interpret the same words again and they could disagree.

## Still open

- **Address:** how an agent moves to a closer form of address or tone.
- **Real and fictional:** what may flow between real conversation and a fictional space, in each direction.
- **Core contract:** the final list of fields a Core declares, including required and optional engines.
- **Names:** whether the engines and the core slot are renamed. Every current name stays until then.

When the dialogue closes, LINA's records about parts Psyche now owns, such as its 0033 and 0034, need to be retired together with LINA's maintainers.

## Consequences

Two parts of 0005 no longer hold: that affection, friendship, moods and tastes are Moirai's, and that every World event is fiction. In 0006, agents who share a goal were wholly LINA's. Psyche now owns how a room runs, and the product still owns its purpose, who takes part and whether the result is accepted.

Today's code still follows 0005. The [design map](../../.design-map/map.json) holds the mechanisms, tests and research, and its cards stay closed to implementation until the open questions are settled.

A later change must not let mood reach work, must not give Cradle a voice of its own, must not let one space's switch or withdrawal policy govern another, and must not make a projection the only copy of anything.
