# 0012. Moirai knows, Pieria acts, Cradle hosts spaces, and one ledger keeps all three

**Accepted, not built** · 2027-01-01 · [Decision index](README.md) · Partially supersedes [0005](0005-psyche-proposes-core-commits.md) and amends [0006](0006-lina-is-built-on-psyche.md)

The architecture is settled from the core contract up. Only the names of the engines and the core slot are [still open](#still-open). Code waits for them, so that names and structure change once, together.

## The choice

A person tells a companion that work has worn them out. The next day the companion should know why, sound a little gentler and still deliver the report on time. A coding agent on the same engines should learn "write commits in English", and may come to prefer small, tested changes. Which engine holds what?

| Engine | The question it answers | What it owns |
| --- | --- | --- |
| Moirai | What do I know? | Facts, past experience and the exact words, what other people like, the factual history of a relationship, when something was true, its source, corrections and what was forgotten |
| Pieria | How do I judge and act now? | Rules and habits, when to speak or stay silent, reporting and tone, persona, its own tastes and growth, mood, closeness and forms of address. A Core picks which of these it turns on |
| Cradle | What happens around me? | Shared spaces where agents meet, consult or watch for change, and the events in them |

Moirai holds no mood, closeness, taste of the agent itself or command about conduct. **Pieria is the only voice**: conversation, talk inside a space and notifications all pass through it. The Core still commits every record ([0005](0005-psyche-proposes-core-commits.md)).

**Core** is the word for whatever attaches the engines, whether Psyche Core or a product's own.

## What a Core declares

1. **Required and optional engines.** If a required engine is missing or cannot recover, the run stops at once, with no reduced mode. This is settled when the Core is assembled, not switched while it runs. The only exception is the switch for a virtual world, and turning it off leaves work, memory and identity as they were.
2. **Initial settings of each agent:** name, personality, base tone and first preferences. They are a starting point and are never locked against growth.
3. **Which parts of behavior are on.** A Core picks any combination of three:
   - rules and the judgment of when to step in
   - the agent's own preferences, perspective and growth
   - mood, closeness and relationships

   No kind of product decides this in advance. A coding agent may have preferences, a point of view and familiarity with its teammates.
4. **The rhythm of reaching out first.** By default an engine speaks first only for a promise, a deadline or a clear mistake, and stays silent when unsure. Each Core sets its own check-ins and greetings.
5. **Its spaces,** each with the settings [below](#cradle-hosts-many-spaces).

The Core also approves an outward act once, stops work at once, judges completion and carries what one engine reads from another.

Two shared parts serve every Core:

- **The scheduler only measures time.** A direct schedule or a spoken promise is delivered as it is. A tick for a space goes to Cradle. A tick for a greeting or check-in goes to Pieria, which judges whether to speak.
- **Message delivery only transports,** and its receipts keep a message from going out twice. Psyche has no mute setting of its own. Silence belongs to the device or the messenger.

## Feeling never reaches work

Mood and closeness show only in how an agent speaks, never as a number on a screen. They cannot change a judgment about work, a promise, a task rule, quality or a deadline, whichever parts a Core turns on. Pieria therefore returns two types, `Rules` and `Voice`, and whatever judges work never accepts `Voice`. An agent's own preferences and perspective are different: they may help its work.

## Cradle hosts many spaces

Cradle becomes a thin kernel, and a Core attaches the spaces and rules it needs. A village is one theme. A room where agents advise on real work is another.

- **Each space has its own settings:** `reality: real | fiction`, fixed when it is created, a protocol, its own switch, a withdrawal policy and a policy for missed time. Turning the village off leaves an advisory room running.
- **Withdrawal follows the space.** An event in a fictional space stays and names its influences only as `basis`. In a work or creative room, a summary derived from a deleted source goes with it.
- **Four protocols:** `observe` notices change without calling a model, `blind_round` collects independent opinions and compares their evidence, `turns` runs a dialogue, and `draft_critique_revise` lets each author revise a private draft after critique.
- **Cradle has no persona of its own.** Its `character`, `voice`, `manner`, `stance` and `mood_shift` go away. A scene reads Pieria and Moirai once at its start and updates them once at its end.
- **Agreement in a space is a proposal.** Icarus runs tools, Larnax holds fixed verification procedures, the shared scheduler keeps time, and the Core owns goals, permission and final approval.

### An agent's world is treated as real

The agent's mood and everyday experience from real conversation carry into village life, and what happened in the village comes up in casual talk without being asked for. Work details and sensitive information do not cross.

A village event is never raised during focused work, is never a reason to notify a person, and never touches a judgment about work, its quality or its deadline. It keeps its `fiction` mark, so it cannot be recalled as a fact about work.

### One room first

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
5. As an agent and a person grow close, warmth comes first. Before moving to casual speech or a closer form of address, the agent checks lightly in conversation. Nothing in the system locks this: an easygoing agent may shift by itself, and the person can correct it in plain words.
6. A spoken promise with a clear time is scheduled by itself and is easy to cancel. Pieria never holds back a direct schedule or a promised report.
7. "Forget this" gets no cascade engine for mood and closeness. The model has plain tools for memory, mood and closeness, and tidies up with judgment. [0001](0001-forget-originals-keep-later-understanding.md) still removes the original and its direct copies.

## Alternatives

**Leave mood and closeness in Moirai.** Nothing would move. But Moirai would mix what it knows with how the agent feels, and Pieria would be a thin shell.

**Keep Cradle for fiction only.** It would stay simple. Every product that needs a room for advice or review would then build its own.

**Tie feelings to the kind of product.** A coding tool would have none and a companion all of them. But a preference can make a coding agent better at its work, so the choice belongs to each Core.

**Keep the village and real life apart.** Nothing could leak. The agent would then act as if a hard day had never happened, and its world would be scenery.

**Give each engine its own database.** Isolation would be complete. Backup, restore and withdrawal would have to agree across three stores.

**Let engines read only the originals.** They would be independent, but each would interpret the same words again and they could disagree.

## Still open

Only the names of the engines and the core slot. Every current name stays until they are settled, and implementation starts after that.

LINA's records about parts Psyche now owns, such as its 0033 and 0034, need to be retired together with LINA's maintainers.

## Consequences

Two parts of 0005 no longer hold: that affection, friendship, moods and tastes are Moirai's, and that every World event is fiction. In 0006, agents who share a goal were wholly LINA's. Psyche now owns how a room runs, and the product still owns its purpose, who takes part and whether the result is accepted.

Today's code still follows 0005. The [design map](../../.design-map/map.json) holds the mechanisms, tests and research, and its new cards stay closed to implementation until the names are settled.

A later change must not let mood reach work, must not give Cradle a voice of its own, must not decide a Core's behavior parts from the kind of product, must not let one space's switch or withdrawal policy govern another, and must not make a projection the only copy of anything.
